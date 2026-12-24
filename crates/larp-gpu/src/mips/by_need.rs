//! The kept side by need (`LARP_KEPT_BY_NEED`): the kept textures may fill what
//! the card's target leaves, less the room the next textures take, in place of a
//! fixed ceiling and a fixed reserve ("The limit" in the parent's notes).
//!
//! The room left is told from what the card holds beside the streamed textures'
//! heaps, at its most in the last seconds: the other pools grow and shrink by
//! hundreds of megabytes while the title streams, and a ceiling from one look
//! would give their room away. It is held to the target and not to the budget,
//! as use past the target thins the textures shown and sheds buffer copies.

use std::collections::VecDeque;

use crate::cardmem::Figures;

/// How long [`Most`] remembers: this many runs of this many frames.
const RUNS: usize = 8;
const RUN_FRAMES: u64 = 60;
/// The looks whose placements together are the need: about as many as a
/// dropped texture takes to go ([`super::GOING_FRAMES`]), twice.
const NEED_LOOKS: usize = 2 * super::GOING_FRAMES as usize;
/// The part of the streamed textures' share of the card that stays free: heaps
/// in use are never full, and new textures go into their holes.
const SLACK_PART: u64 = 8;

/// The most of a figure in the last [`RUNS`] runs of [`RUN_FRAMES`] frames, each
/// kept with its run's number.
#[derive(Default)]
struct Most([(u64, u64); RUNS]);

impl Most {
    /// Takes the figure at `frame`; the most of the runs remembered.
    fn look(&mut self, frame: u64, figure: u64) -> u64 {
        let run = frame / RUN_FRAMES;
        let slot = &mut self.0[(run % RUNS as u64) as usize];
        *slot = (run, if slot.0 == run { slot.1.max(figure) } else { figure });
        let recent = self.0.iter().filter(|&&(at, _)| at <= run && run - at < RUNS as u64);
        recent.map(|&(_, most)| most).max().unwrap_or(figure)
    }
}

/// The host textures' heaps at a look at the card.
#[derive(Clone, Copy)]
pub(super) struct Reading {
    /// Their bytes, and those of them taken by pieces that are not on their
    /// way out (`crate::texheap::held_bytes`).
    pub(super) held: [u64; 2],
    /// The bytes of all textures placed since the start.
    pub(super) placed: u64,
    /// The size of a heap.
    pub(super) block: u64,
}

impl Reading {
    /// None before the first texture.
    pub(super) fn now() -> Option<Self> {
        Some(Self {
            held: crate::texheap::held_bytes()?,
            placed: crate::texheap::placed_bytes(),
            block: crate::texheap::block(),
        })
    }
}

/// What the ceiling by need goes by, from look to look. Under the handles' lock.
#[derive(Default)]
pub(super) struct Need {
    /// Read ahead of a look, taken by it.
    pub(super) reading: Option<Reading>,
    others: Most,
    placed: Most,
    /// [`Reading::placed`] at the last looks.
    totals: VecDeque<u64>,
}

impl Need {
    /// The bytes the kept side may hold at a look in `frame`, with `kept` bytes
    /// kept now and `going` bytes dropped that the heaps still count, and the
    /// bytes the textures shown are past what leaves it anything. `None`,
    /// for the fixed rule, with nothing read or the use past the budget.
    pub(super) fn ceiling(&mut self, frame: u64, card: Figures, kept: u64, going: u64) -> Option<(u64, u64)> {
        let Reading { held: [heaps, taken], placed, block } = self.reading.take()?;
        let others = self.others.look(frame, card.used.saturating_sub(heaps));
        if self.totals.len() > NEED_LOOKS {
            self.totals.pop_front();
        }
        self.totals.push_back(placed);
        let lately = placed.saturating_sub(self.totals[0]);
        let need = self.placed.look(frame, lately);
        if card.used > card.budget {
            return None;
        }
        let share = card.target().saturating_sub(others);
        let slack = (2 * block).max(share / SLACK_PART);
        let (ceiling, short) = ceiling_of(share, need.max(slack), taken.saturating_sub(going), kept);
        if frame.is_multiple_of(600) {
            let mb = |bytes: u64| bytes >> 20;
            tracing::debug!(
                used_mb = mb(card.used),
                target_mb = mb(card.target()),
                others_mb = mb(others),
                need_mb = mb(need),
                slack_mb = mb(slack),
                kept_mb = mb(kept),
                ceiling_mb = mb(ceiling),
                short_mb = mb(short),
                "kept mip levels: the ceiling by need"
            );
        }
        Some((ceiling, short))
    }
}

/// The most that may be kept, of a `share` of the card for the streamed
/// textures with `room` of it left free, where `taken` bytes are in use, `kept`
/// of them by the kept side itself; and the bytes by which that is below zero.
/// One of the two is zero.
fn ceiling_of(share: u64, room: u64, taken: u64, kept: u64) -> (u64, u64) {
    let (has, wants) = (share.saturating_add(kept), room.saturating_add(taken));
    (has.saturating_sub(wants), wants.saturating_sub(has))
}

/// `LARP_KEPT_BY_NEED`, off unless switched on.
pub(super) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = larp_core::switch::on("LARP_KEPT_BY_NEED");
        if on {
            tracing::info!(
                "kept mip levels: as many are kept as the card's target leaves room for (LARP_KEPT_BY_NEED; \
                 LARP_KEPT_MIPS_MB, if set, wins)"
            );
        }
        on
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    #[test]
    fn the_ceiling_is_what_the_share_leaves_past_the_room() {
        // A share of 1400 MB, 175 of it to stay free: 1225 MB for what is shown and kept.
        let of = |taken: u64, kept: u64| {
            let (ceiling, short) = ceiling_of(1400 * MB, 175 * MB, taken * MB, kept * MB);
            (ceiling / MB, short / MB)
        };
        assert_eq!(of(1000, 0), (225, 0));
        assert_eq!(of(1200, 200), (225, 0), "the kept side's own bytes do not count against it");
        assert_eq!(of(1300, 200), (125, 0), "75 MB too much: that much of the kept side goes");
        assert_eq!(of(1600, 200), (0, 175), "the shown textures alone are 175 MB past it");
    }

    #[test]
    fn a_figures_most_is_remembered_for_eight_runs_and_then_forgotten() {
        let mut most = Most::default();
        assert_eq!(most.look(6000, 5600), 5600);
        assert_eq!(most.look(6001, 5400), 5600);
        assert_eq!(most.look(6000 + 7 * RUN_FRAMES, 5300), 5600);
        assert_eq!(most.look(6000 + 8 * RUN_FRAMES, 5200), 5300);
        assert_eq!(most.look(6000 + 40 * RUN_FRAMES, 5), 5, "nothing recent");
    }

    #[test]
    fn a_burst_of_new_textures_and_the_other_pools_most_lower_the_ceiling() {
        // Target 7000 MB less 218.75; the others hold 5000, the heaps 1500.
        let card = Figures { budget: 7000 * MB, system: 7000 * MB, used: 6500 * MB };
        let reading = |placed: u64| Some(Reading { held: [1500 * MB, 1200 * MB], placed: placed * MB, block: 32 * MB });
        let mut need = Need::default();
        assert_eq!(need.ceiling(0, card, 0, 0), None, "nothing read");
        let share = card.target() - 5000 * MB;
        let calm = share - share / 8 - 1200 * MB;
        need.reading = reading(900);
        assert_eq!(need.ceiling(1, card, 0, 0), Some((calm, 0)), "what was placed before the first look is no need");
        need.reading = reading(1300);
        assert_eq!(need.ceiling(2, card, 0, 0), Some((share - 400 * MB - 1200 * MB, 0)), "400 MB placed since");
        need.reading = reading(1300);
        assert_eq!(need.ceiling(3, card, 0, 50 * MB), Some((share - 400 * MB - 1150 * MB, 0)), "50 MB are on their way out");

        // The other pools give 300 MB back: still counted, until eight runs have gone by.
        let less = Figures { used: 6200 * MB, ..card };
        need.reading = reading(1300);
        assert_eq!(need.ceiling(4, less, 0, 0), Some((share - 400 * MB - 1200 * MB, 0)));
        for look in 0..=NEED_LOOKS as u64 {
            need.reading = reading(1300);
            need.ceiling(5 + look, less, 0, 0);
        }
        need.reading = reading(1300);
        let share = less.target() - 4700 * MB;
        assert_eq!(need.ceiling(9 * RUN_FRAMES, less, 0, 0), Some((share - share / 8 - 1200 * MB, 0)));

        need.reading = reading(1300);
        let over = Figures { used: 7001 * MB, ..card };
        assert_eq!(need.ceiling(9 * RUN_FRAMES + 1, over, 0, 0), None, "past the budget the fixed rule holds");
    }
}
