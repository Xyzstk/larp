// SPDX-License-Identifier: GPL-3.0-or-later
//! The launcher's window while the game runs: minimised at the start and brought
//! back at the end, if the player wants that.
//!
//! The launcher itself stays. The game would go on without it, and LARP keeps its own
//! log and play time, but nobody would record the run with its frame rate or say that
//! it crashed. STOP would be gone, and a launcher opened again does not know of the
//! game: it would start a second one, or install over the one that runs.

/// What the window has been asked to do for the run that is on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowForGame {
    /// It is the player's.
    #[default]
    Free,
    /// The game has just started: to be minimised.
    Minimise,
    /// Minimised for the game. `seen`: the system has said that it is.
    Minimised { seen: bool },
}

impl WindowForGame {
    /// One frame. `playing`: a game started from here, or anything of it, still runs.
    /// `minimised`: what the system says of the window. The answer is what the window
    /// is to do: `Some(true)` minimise, `Some(false)` come back.
    pub fn step(&mut self, playing: bool, minimised: bool) -> Option<bool> {
        match *self {
            WindowForGame::Free => None,
            // A game that ended at once: the message about it is on screen already.
            WindowForGame::Minimise if !playing => {
                *self = WindowForGame::Free;
                None
            }
            WindowForGame::Minimise => {
                *self = WindowForGame::Minimised { seen: false };
                Some(true)
            }
            // The player opened it while playing: from now on it is theirs.
            WindowForGame::Minimised { seen: true } if !minimised => {
                *self = WindowForGame::Free;
                None
            }
            WindowForGame::Minimised { .. } if playing => {
                if minimised {
                    *self = WindowForGame::Minimised { seen: true };
                }
                None
            }
            WindowForGame::Minimised { .. } => {
                *self = WindowForGame::Free;
                Some(false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_minimised_once_and_comes_back_only_when_the_game_is_over() {
        let mut window = WindowForGame::Minimise;
        assert_eq!(window.step(true, false), Some(true));
        // The system takes a moment to say so.
        assert_eq!(window.step(true, false), None);
        for _ in 0..3 {
            assert_eq!(window.step(true, true), None);
        }
        assert_eq!(window.step(false, true), Some(false));
        assert_eq!(window, WindowForGame::Free);
        assert_eq!(window.step(false, false), None);
    }

    #[test]
    fn a_window_the_player_opened_while_playing_is_left_alone() {
        let mut window = WindowForGame::Minimise;
        window.step(true, false);
        window.step(true, true);
        assert_eq!(window.step(true, false), None);
        assert_eq!(window, WindowForGame::Free);
        // Minimised again by hand: not brought back either.
        assert_eq!(window.step(true, true), None);
        assert_eq!(window.step(false, true), None);
    }

    #[test]
    fn a_start_that_fails_at_once_leaves_the_window_where_it_is() {
        let mut window = WindowForGame::Minimise;
        assert_eq!(window.step(false, false), None);
        assert_eq!(window, WindowForGame::Free);
        // One that fails a moment later brings it back.
        let mut window = WindowForGame::Minimise;
        window.step(true, false);
        assert_eq!(window.step(false, false), Some(false));
    }

    #[test]
    fn without_the_setting_nothing_happens() {
        let mut window = WindowForGame::default();
        for (playing, minimised) in [(true, false), (true, true), (false, true)] {
            assert_eq!(window.step(playing, minimised), None);
        }
    }
}
