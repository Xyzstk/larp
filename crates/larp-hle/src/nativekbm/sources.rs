//! What the title's mapper was told of each key, mouse button and wheel
//! notch, against what is held: a key goes up under the number it went down
//! as, an event the mapper dropped is sent again, and nothing stays down
//! after the focus is lost.

/// Keys, then the mouse buttons and the wheel's two notches.
const KEYS: usize = 0x100;
const MOUSE_FIRST: u32 = 0x1000;
const MOUSE_COUNT: usize = 10;
const COUNT: usize = KEYS + MOUSE_COUNT;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Sent {
    param: u32,
    level: f32,
}

#[derive(Clone, Copy, Debug, Default)]
struct Source {
    /// How far it is held: 1 for a key, less for a button sent as a trigger.
    level: f32,
    /// What the mapper has of it.
    sent: Option<Sent>,
}

/// An event the mapper still has to get.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Due {
    pub key: u32,
    pub level: f32,
    /// The number it went down as; `None`: not down yet.
    pub param: Option<u32>,
}

pub(super) struct Sources([Source; COUNT]);

fn index(key: u32) -> Option<usize> {
    if key < KEYS as u32 {
        return Some(key as usize);
    }
    let i = key.checked_sub(MOUSE_FIRST)? as usize;
    (i < MOUSE_COUNT).then_some(KEYS + i)
}

fn key_of(index: usize) -> u32 {
    if index < KEYS { index as u32 } else { MOUSE_FIRST + (index - KEYS) as u32 }
}

impl Sources {
    pub(super) const fn new() -> Self {
        Self([Source { level: 0.0, sent: None }; COUNT])
    }

    /// The key is a source kept here (not an axis or the cursor).
    pub(super) fn keeps(key: u32) -> bool {
        index(key).is_some()
    }

    /// `key` is held this far now (0: let go). The number its event has to
    /// go as, when it is down already.
    pub(super) fn held(&mut self, key: u32, level: f32) -> Option<u32> {
        let s = &mut self.0[index(key)?];
        s.level = level;
        s.sent.map(|sent| sent.param)
    }

    /// The mapper took `key` at `level` as `param`.
    pub(super) fn queued(&mut self, key: u32, param: u32, level: f32) {
        if let Some(i) = index(key) {
            self.0[i].sent = (level > 0.0).then_some(Sent { param, level });
        }
    }

    /// `key` is somebody else's until it goes down again.
    pub(super) fn forget(&mut self, key: u32) {
        if let Some(i) = index(key) {
            self.0[i] = Source::default();
        }
    }

    /// Nothing counts as held any more: what the mapper has down is due.
    pub(super) fn let_go(&mut self) {
        for s in &mut self.0 {
            s.level = 0.0;
        }
    }

    /// The device left the mapper, which keeps nothing of it.
    pub(super) fn detached(&mut self) {
        for s in &mut self.0 {
            s.sent = None;
        }
    }

    /// The device came to the mapper, which was told of the keys `down`
    /// under their own numbers.
    pub(super) fn attached(&mut self, down: impl Fn(u32) -> bool) {
        for (i, s) in self.0.iter_mut().enumerate() {
            let key = key_of(i);
            let is_down = i < KEYS && down(key);
            *s = if is_down {
                Source { level: 1.0, sent: Some(Sent { param: key, level: 1.0 }) }
            } else {
                Source::default()
            };
        }
    }

    /// What differs from what the mapper has.
    pub(super) fn due(&self) -> Vec<Due> {
        self.0
            .iter()
            .enumerate()
            .filter(|(_, s)| s.sent.map_or(0.0, |sent| sent.level) != s.level)
            .map(|(i, s)| Due { key: key_of(i), level: s.level, param: s.sent.map(|sent| sent.param) })
            .collect()
    }

    /// Something of the device is down in the mapper.
    #[cfg(test)]
    fn any_down(&self) -> bool {
        self.0.iter().any(|s| s.sent.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F: u32 = 0x46;
    const ALIAS: u32 = 0x97;
    const RIGHT: u32 = 0x1001;

    /// The mapper of a test: takes everything unless told not to.
    fn press(s: &mut Sources, key: u32, route: u32, level: f32, takes: bool) -> u32 {
        let param = s.held(key, level).unwrap_or(route);
        if takes {
            s.queued(key, param, level);
        }
        param
    }

    #[test]
    fn a_key_goes_up_as_what_it_went_down_as() {
        let mut s = Sources::new();
        assert_eq!(press(&mut s, F, ALIAS, 1.0, true), ALIAS);
        // Its route is another one by now.
        assert_eq!(press(&mut s, F, F, 1.0, true), ALIAS, "a repeat");
        assert_eq!(press(&mut s, F, F, 0.0, true), ALIAS, "the release");
        assert!(!s.any_down());
        assert_eq!(press(&mut s, F, F, 1.0, true), F, "the next press chooses again");
    }

    #[test]
    fn a_dropped_event_is_due_until_the_mapper_takes_it() {
        let mut s = Sources::new();
        press(&mut s, F, ALIAS, 1.0, false);
        assert_eq!(s.due(), [Due { key: F, level: 1.0, param: None }]);
        s.queued(F, ALIAS, 1.0);
        assert_eq!(s.due(), []);
        press(&mut s, F, F, 0.0, false);
        assert_eq!(s.due(), [Due { key: F, level: 0.0, param: Some(ALIAS) }]);
        s.queued(F, ALIAS, 0.0);
        assert_eq!(s.due(), []);
    }

    /// Pressed and let go while the mapper took nothing: nothing to undo.
    #[test]
    fn a_press_that_never_arrived_leaves_no_release() {
        let mut s = Sources::new();
        press(&mut s, F, F, 1.0, false);
        press(&mut s, F, F, 0.0, false);
        assert_eq!(s.due(), []);
    }

    #[test]
    fn a_lost_focus_makes_every_key_down_due() {
        let mut s = Sources::new();
        press(&mut s, F, ALIAS, 1.0, true);
        press(&mut s, RIGHT, RIGHT, 0.4, true);
        s.let_go();
        assert_eq!(
            s.due(),
            [Due { key: F, level: 0.0, param: Some(ALIAS) }, Due { key: RIGHT, level: 0.0, param: Some(RIGHT) }]
        );
        s.queued(F, ALIAS, 0.0);
        s.queued(RIGHT, RIGHT, 0.0);
        assert!(!s.any_down());
        assert_eq!(s.due(), []);
    }

    #[test]
    fn a_trigger_value_is_due_when_it_changed() {
        let mut s = Sources::new();
        press(&mut s, RIGHT, ALIAS, 0.2, true);
        press(&mut s, RIGHT, RIGHT, 0.3, false);
        assert_eq!(s.due(), [Due { key: RIGHT, level: 0.3, param: Some(ALIAS) }]);
    }

    /// Let go while the device was out of the mapper: no key stays down.
    #[test]
    fn detaching_forgets_what_the_mapper_had() {
        let mut s = Sources::new();
        press(&mut s, F, ALIAS, 1.0, true);
        s.detached();
        press(&mut s, F, F, 0.0, false);
        assert_eq!(s.due(), []);
        s.attached(|k| k == F);
        assert_eq!(press(&mut s, F, ALIAS, 0.0, true), F, "attached with F down as itself");
    }

    #[test]
    fn a_forgotten_key_is_not_released() {
        let mut s = Sources::new();
        press(&mut s, F, ALIAS, 1.0, true);
        s.forget(F);
        assert_eq!(s.held(F, 0.0), None);
        assert_eq!(s.due(), []);
    }

    #[test]
    fn axes_are_not_sources() {
        for key in [0x100a, 0x100b, 0x2000, 0x3000, 0xf000] {
            assert!(!Sources::keeps(key), "{key:#x}");
        }
        assert!(Sources::keeps(0x1009) && Sources::keeps(0xff));
    }
}
