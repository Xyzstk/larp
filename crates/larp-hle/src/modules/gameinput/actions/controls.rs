//! The title's table of input controls, for the checks that tell one interaction on the screen from another by the
//! controls it turned on.
//!
//! An input tick reads the table's head once, and one piece of memory for each control it asks for. The whole table is
//! looked through only when it changed, or [`RETRY`] ticks after a control that was asked for was missing.
use std::mem::size_of;

const COUNT: usize = 0x0ab7_7bd4;
const TABLE: usize = 0x0ab7_7bd8;
const HEAD: usize = size_of::<u32>() + size_of::<usize>();
const _: () = assert!(TABLE == COUNT + size_of::<u32>());
/// More controls than this is not the title's table.
const MOST: usize = 4096;
const SIZE: usize = 0x160;
/// The fields read of a control: its state, its hash and its mode.
const STATE: usize = 0x84;
const HASH: usize = 0x128;
const MODE: usize = 0x158;
const FIELDS: usize = MODE + size_of::<u32>() - STATE;
/// Ticks before a table without one of the controls asked for is looked through again: the title may add them later
/// at the same address and count.
const RETRY: u8 = 30;
/// How long an interaction that shows only on some ticks counts as on, in microseconds.
const DRESS_HOLD: u64 = 200_000;

const TIMED: [u32; 2] = [0xfda8_3190, 0xb283_18c0];
const FOCUS: u32 = 0xa09d_7e9b;
const SHOP_UNLOAD: [u32; 2] = [0x89ea_3fa5, 0xd596_cfb0];
const AUTOPILOT: u32 = 0x3d02_8483;
const WITHDRAW: [u32; 4] = [0x26a1_8f47, 0xf63a_17f9, 0x4749_6305, 0xf2bb_78bb];
const PHONE_AMOUNT: [u32; 4] = [0xad7f_cc5b, 0x65f9_ec5b, 0xf2bb_78bb, 0x4749_6305];
const DRESS_PROMPT: [u32; 3] = [0x26a1_8f47, 0xf63a_17f9, 0xf2bb_78bb];
const DRESS: [u32; 3] = [0x2eab_0795, 0x26a1_8f47, 0xf2bb_78bb];
const GALLERY_ENTRY: u32 = 0x360f_061b;
const GALLERY_MENU: [u32; 2] = [0x5329_6b75, 0x3085_88e6];
const DESTINATIONS: [u32; 4] = [0xd596_cfb0, 0xfbd7_b3e6, 0x43db_f61f, 0x3085_88e6];
const SHOWER: [u32; 3] = [0x3085_88e6, 0xf431_d57a, 0x07b8_beaf];
/// Aiming something to throw: on with state 2.
pub(super) const THROW: u32 = 0x0d1c_ac3e;
/// The arm of a working vehicle.
pub(super) const VEHICLE_ARM: u32 = 0x2314_77f0;
/// An app of the phone offered by a key of its own.
pub(super) const QUICK_APP: u32 = 0xbd38_566b;

/// Copies the title's bytes at an address into the buffer; `false` if they cannot be read.
type Memory = Box<dyn FnMut(usize, &mut [u8]) -> bool>;

/// What a control reads now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Control {
    /// 0 while the control is off; the other values name what the title waits for.
    pub state: u32,
    pub mode: u32,
}

/// What is at the place a control was last found at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place { Found(Control), Other, Missing }

pub(super) struct Controls {
    memory: Memory,
    table: usize,
    count: usize,
    /// Every hash asked for so far, with its place in the table (`None`: not there).
    known: Vec<(u32, Option<usize>)>,
    /// Ticks left until the table is looked through again for a control that was missing; 0 for none.
    retry: u8,
    /// The table was looked through during this tick.
    looked: bool,
    /// The last tick getting dressed was seen.
    dressed: Option<u64>,
    /// The table's bytes of the last look, kept so that a look allocates only once.
    snapshot: Vec<u8>,
}

impl Default for Controls {
    fn default() -> Self {
        // SAFETY: `Controls` asks only for the title's control table.
        Self::over(Box::new(|at, buffer| unsafe { crate::memcheck::read_bytes(at, buffer) }))
    }
}

fn word(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_ne_bytes(bytes.get(at..at.checked_add(size_of::<u32>())?)?.try_into().ok()?))
}

/// The address of field `offset` of control `n` in `table`, if it does not overflow.
fn field(table: usize, n: usize, offset: usize) -> Option<usize> {
    n.checked_mul(SIZE)?.checked_add(offset)?.checked_add(table)
}

impl Controls {
    fn over(memory: Memory) -> Self {
        // Known from the start, so that the first tick looks for all of them at once.
        let groups: [&[u32]; 10] = [&TIMED, &[FOCUS, AUTOPILOT, GALLERY_ENTRY, THROW, VEHICLE_ARM, QUICK_APP], &SHOP_UNLOAD,
            &WITHDRAW, &PHONE_AMOUNT, &DRESS_PROMPT, &DRESS, &GALLERY_MENU, &DESTINATIONS, &SHOWER];
        let mut known: Vec<(u32, Option<usize>)> = Vec::with_capacity(32);
        for &hash in groups.into_iter().flatten() {
            if known.iter().all(|&(other, _)| other != hash) { known.push((hash, None)); }
        }
        Self { memory, table: 0, count: 0, known, retry: 0, looked: false, dressed: None, snapshot: Vec::new() }
    }

    /// Reads the table's head. Called once at the start of an input tick, before [`Controls::get`].
    pub(super) fn tick(&mut self, base: usize) {
        self.looked = false;
        let mut head = [0; HEAD];
        let (count, table) = match base.checked_add(COUNT) {
            Some(at) if (self.memory)(at, &mut head) => (
                u32::from_ne_bytes(std::array::from_fn(|n| head[n])) as usize,
                usize::from_ne_bytes(std::array::from_fn(|n| head[size_of::<u32>() + n])),
            ),
            _ => (0, 0),
        };
        let sound = table != 0 && count <= MOST && field(table, count, 0).is_some();
        let (count, table) = if sound { (count, table) } else { (0, 0) };
        let due = self.retry == 1;
        self.retry = self.retry.saturating_sub(1);
        let moved = (self.table, self.count) != (table, count);
        (self.table, self.count) = (table, count);
        if moved || due { self.look(); }
    }

    /// Looks the whole table through for the known hashes: from one copy of it, or control by control where the copy
    /// fails.
    fn look(&mut self) {
        self.looked = true;
        self.retry = 0;
        for (_, place) in &mut self.known { *place = None; }
        if self.count == 0 || self.known.is_empty() { return; }
        let Some(length) = field(0, self.count - 1, HASH + size_of::<u32>()) else { return };
        self.snapshot.resize(length, 0);
        let copied = (self.memory)(self.table, &mut self.snapshot);
        for n in 0..self.count {
            let hash = if copied { field(0, n, HASH).and_then(|at| word(&self.snapshot, at)) } else {
                let mut bytes = [0; size_of::<u32>()];
                field(self.table, n, HASH).filter(|&at| (self.memory)(at, &mut bytes)).map(|_| u32::from_ne_bytes(bytes))
            };
            if let Some(hash) = hash
                && let Some((_, place)) = self.known.iter_mut().find(|(known, place)| *known == hash && place.is_none())
            {
                *place = Some(n);
            }
        }
    }

    /// The control `hash` now, or `None` if the title's table has none.
    pub(super) fn get(&mut self, hash: u32) -> Option<Control> {
        if self.count == 0 { return None; }
        let known = self.known.iter().position(|&(known, _)| known == hash).unwrap_or_else(|| {
            self.known.push((hash, None));
            self.looked = false;
            self.known.len() - 1
        });
        let mut found = self.at(known);
        // The title can put another control in the place without moving the table: looked for at once.
        let replaced = found == Place::Other;
        if !self.looked && (replaced || found == Place::Missing && self.retry == 0) {
            self.look();
            found = self.at(known);
        }
        if let Place::Found(control) = found { return Some(control); }
        if self.retry == 0 { self.retry = RETRY; }
        None
    }

    fn at(&mut self, known: usize) -> Place {
        let (hash, Some(n)) = self.known[known] else { return Place::Missing };
        let mut bytes = [0; FIELDS];
        let Some(at) = field(self.table, n, STATE) else { return Place::Missing };
        if !(self.memory)(at, &mut bytes) { return Place::Missing; }
        let read = |offset: usize| u32::from_ne_bytes(std::array::from_fn(|n| bytes[offset - STATE + n]));
        if read(HASH) != hash { return Place::Other; }
        Place::Found(Control { state: read(STATE), mode: read(MODE) })
    }

    /// The control's state, 0 (off) if the title's table has none.
    pub(super) fn state(&mut self, hash: u32) -> u32 { self.get(hash).map_or(0, |control| control.state) }

    /// The state of each control, or `None` if one of them is missing.
    pub(super) fn states<const N: usize>(&mut self, hashes: [u32; N]) -> Option<[u32; N]> {
        let mut states = [0; N];
        for (state, hash) in states.iter_mut().zip(hashes) { *state = self.get(hash)?.state; }
        Some(states)
    }

    /// The two controls of a timed interaction.
    pub(super) fn timed(&mut self) -> bool { self.states(TIMED) == Some([1, 1]) }

    /// Something to focus on, before or while its control is held.
    pub(super) fn focus_target(&mut self) -> bool {
        self.get(FOCUS).is_some_and(|control| {
            matches!((control.state, control.mode), (1 | 3, 8 | 14) | (2 | 4, 14))
        })
    }

    pub(super) fn shop_unload(&mut self) -> bool {
        self.states(SHOP_UNLOAD).is_some_and(|[unload, extra]| unload == 1 && extra != 0)
    }

    pub(super) fn autopilot(&mut self) -> bool { self.state(AUTOPILOT) == 1 }

    pub(super) fn withdraw(&mut self) -> bool {
        matches!(self.states(WITHDRAW), Some([3, 3 | 4, 0 | 2, 11 | 12]))
    }

    pub(super) fn phone_amount(&mut self) -> bool {
        self.states(PHONE_AMOUNT) == Some([1, 1, 5, 1])
    }

    /// Getting dressed: its prompt, or the interaction itself, which shows only on some ticks.
    pub(super) fn dress(&mut self, now: u64) -> bool {
        if matches!(self.states(DRESS), Some([3, 3 | 4, 12] | [2, 1, 12])) { self.dressed = Some(now); }
        if self.dressed.is_some_and(|at| now.saturating_sub(at) <= DRESS_HOLD) { return true; }
        matches!(DRESS_PROMPT.map(|hash| self.get(hash)), [Some(Control { state: first, mode: 14 }),
            Some(Control { state: second, .. }), Some(Control { state: third, mode: 14 })]
            if matches!((first, second, third), (6, 5, 16) | (1, 0, 12)))
    }

    pub(super) fn gallery_entry(&mut self) -> bool { self.state(GALLERY_ENTRY) == 1 }

    /// The gallery's zoom and back controls.
    pub(super) fn gallery_menu(&mut self) -> Option<[u32; 2]> { self.states(GALLERY_MENU) }

    pub(super) fn destinations(&mut self) -> bool {
        self.states(DESTINATIONS) == Some([1; 4])
    }

    pub(super) fn shower(&mut self) -> bool {
        self.states(SHOWER).is_some_and(|states| states.iter().all(|&state| state > 0))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    use std::rc::Rc;

    pub(in super::super) const BASE: usize = 0x1000;
    const AT: usize = 0x10_0000;

    /// A title's memory with a control table in it.
    #[derive(Default)]
    pub(in super::super) struct Title {
        /// Hash, state and mode of each control.
        pub entries: RefCell<Vec<(u32, u32, u32)>>,
        table: Cell<usize>,
        /// The whole table cannot be copied at once.
        split: Cell<bool>,
        /// Controls whose memory cannot be read.
        lost: RefCell<Vec<usize>>,
        /// Reads of the head, of a control's hash alone, of a control's fields, and of the whole table.
        reads: Cell<[usize; 4]>,
    }

    impl Title {
        pub(in super::super) fn new(entries: &[(u32, u32, u32)]) -> Rc<Self> {
            let title = Self::default();
            *title.entries.borrow_mut() = entries.to_vec();
            title.table.set(AT);
            Rc::new(title)
        }

        fn read(&self, at: usize, buffer: &mut [u8]) -> bool {
            let entries = self.entries.borrow();
            let count = |kind: usize| {
                let mut reads = self.reads.get();
                reads[kind] += 1;
                self.reads.set(reads);
            };
            if at == BASE + COUNT {
                count(0);
                buffer[..4].copy_from_slice(&(entries.len() as u32).to_ne_bytes());
                buffer[4..].copy_from_slice(&self.table.get().to_ne_bytes());
                return true;
            }
            let bytes: BTreeMap<usize, u8> = entries.iter().enumerate()
                .filter(|(n, _)| !self.lost.borrow().contains(n))
                .flat_map(|(n, &(hash, state, mode))| [(STATE, state), (HASH, hash), (MODE, mode)].into_iter()
                    .flat_map(move |(offset, value)| value.to_ne_bytes().into_iter().enumerate()
                        .map(move |(i, byte)| (n * SIZE + offset + i, byte))))
                .collect();
            let from = at.checked_sub(self.table.get()).expect("a read below the table");
            assert!(from + buffer.len() <= entries.len() * SIZE, "a read past the table");
            let whole = buffer.len() > SIZE;
            count(if whole { 3 } else if buffer.len() == 4 { 1 } else { 2 });
            if whole && self.split.get() || !whole && self.lost.borrow().contains(&(from / SIZE)) { return false; }
            for (i, byte) in buffer.iter_mut().enumerate() { *byte = bytes.get(&(from + i)).copied().unwrap_or(0); }
            true
        }

        fn took(&self) -> [usize; 4] { self.reads.replace([0; 4]) }
    }

    pub(in super::super) fn controls(title: &Rc<Title>) -> Controls {
        let title = Rc::clone(title);
        Controls::over(Box::new(move |at, buffer| title.read(at, buffer)))
    }

    #[test]
    fn controls_are_found_with_one_copy_and_then_read_one_by_one() {
        let title = Title::new(&[(1, 0, 0), (TIMED[1], 1, 0), (2, 0, 0), (TIMED[0], 1, 0), (THROW, 2, 0)]);
        let mut controls = controls(&title);
        controls.tick(BASE);
        assert_eq!(title.took(), [1, 0, 0, 1], "the head and one copy of the table");
        assert!(controls.timed());
        assert_eq!(controls.state(THROW), 2);
        assert_eq!(title.took(), [0, 0, 3, 0]);
        controls.tick(BASE);
        assert!(controls.timed());
        assert_eq!(title.took(), [1, 0, 2, 0], "a table that stands is not looked through again");
        title.entries.borrow_mut()[1].1 = 0;
        assert!(!controls.timed());
    }

    #[test]
    fn a_control_that_moved_is_found_in_the_same_tick() {
        let title = Title::new(&[(1, 0, 0), (AUTOPILOT, 1, 0), (2, 0, 0)]);
        let mut controls = controls(&title);
        controls.tick(BASE);
        assert!(controls.autopilot());
        // Rebuilt in place, at the same address and count.
        title.entries.borrow_mut().swap(1, 2);
        controls.tick(BASE);
        title.took();
        assert!(controls.autopilot());
        assert_eq!(title.took(), [0, 0, 2, 1]);
        // Another table.
        title.table.set(AT + 0x8000);
        title.entries.borrow_mut().swap(0, 2);
        controls.tick(BASE);
        assert!(controls.autopilot());
    }

    #[test]
    fn a_missing_control_is_looked_for_again_only_now_and_then() {
        let title = Title::new(&[(1, 0, 0), (2, 0, 0)]);
        let mut controls = controls(&title);
        for _ in 0..3 * usize::from(RETRY) {
            controls.tick(BASE);
            assert!(!controls.autopilot());
            assert!(controls.get(AUTOPILOT).is_none());
        }
        assert_eq!(title.took(), [90, 0, 0, 3], "the first look and two more");
        title.entries.borrow_mut()[0] = (AUTOPILOT, 1, 0);
        let ticks = (1..=usize::from(RETRY)).find(|_| { controls.tick(BASE); controls.autopilot() });
        assert!(ticks.is_some(), "a control added at the same address and count is found");
        // Nobody asks for the other controls, so nothing is looked for.
        title.took();
        for _ in 0..2 * usize::from(RETRY) { controls.tick(BASE); assert!(controls.autopilot()); }
        assert_eq!(title.took()[3], 0);
    }

    #[test]
    fn a_failed_copy_falls_back_to_the_controls_and_a_failed_read_is_no_control() {
        let title = Title::new(&[(1, 0, 0), (AUTOPILOT, 1, 0), (THROW, 2, 0)]);
        title.split.set(true);
        title.lost.borrow_mut().push(2);
        let mut controls = controls(&title);
        controls.tick(BASE);
        assert_eq!(title.took(), [1, 3, 0, 1]);
        assert!(controls.autopilot());
        assert_eq!(controls.state(THROW), 0);
        title.lost.borrow_mut().clear();
        assert!((0..=RETRY).any(|_| { controls.tick(BASE); controls.state(THROW) == 2 }));
    }

    #[test]
    fn no_table_and_an_impossible_one_have_no_controls() {
        for (table, count) in [(0, 1), (AT, 0), (AT, MOST + 1), (usize::MAX - 8, 1)] {
            let mut controls = Controls::over(Box::new(move |at, buffer| {
                assert_eq!(at, BASE + COUNT, "nothing but the head is read");
                buffer[..4].copy_from_slice(&(count as u32).to_ne_bytes());
                buffer[4..].copy_from_slice(&table.to_ne_bytes());
                true
            }));
            for _ in 0..2 {
                controls.tick(BASE);
                assert!(!controls.autopilot(), "{table:#x} {count}");
            }
        }
        // The head itself cannot be read, or its address overflows.
        for base in [BASE, usize::MAX] {
            let mut controls = Controls::over(Box::new(|_, _| false));
            controls.tick(base);
            assert!(!controls.autopilot());
        }
        assert_eq!(field(usize::MAX - 4, 1, HASH), None);
    }

    #[test]
    fn focus_target_includes_the_first_press_without_matching_ordinary_aim() {
        for (state, mode, wanted) in [(1, 8, true), (1, 14, true), (2, 14, true), (3, 8, true), (3, 14, true), (4, 14, true),
            (0, 8, false), (0, 14, false), (1, 10, false), (2, 8, false), (2, 10, false), (3, 10, false), (4, 10, false)] {
            let title = Title::new(&[(FOCUS, state, mode), (1, 0, 0)]);
            let mut controls = controls(&title);
            controls.tick(BASE);
            assert_eq!(controls.focus_target(), wanted, "{state} {mode}");
        }
        let mut none = controls(&Title::new(&[(1, 0, 0)]));
        none.tick(BASE);
        assert!(!none.focus_target());
    }

    #[test]
    fn an_interaction_needs_every_one_of_its_controls() {
        type Check = fn(&mut Controls) -> bool;
        let cases: [(&str, &[(u32, u32, u32)], Check); 8] = [
            ("timed", &[(TIMED[0], 1, 0), (TIMED[1], 1, 0)], Controls::timed),
            ("shop unload", &[(SHOP_UNLOAD[0], 1, 0), (SHOP_UNLOAD[1], 3, 0)], Controls::shop_unload),
            ("withdraw", &[(WITHDRAW[0], 3, 0), (WITHDRAW[1], 4, 0), (WITHDRAW[2], 2, 0), (WITHDRAW[3], 11, 0)], Controls::withdraw),
            ("amount", &[(PHONE_AMOUNT[0], 1, 0), (PHONE_AMOUNT[1], 1, 0), (PHONE_AMOUNT[2], 5, 0), (PHONE_AMOUNT[3], 1, 0)], Controls::phone_amount),
            ("dress prompt", &[(DRESS_PROMPT[0], 6, 14), (DRESS_PROMPT[1], 5, 0), (DRESS_PROMPT[2], 16, 14)], |c| c.dress(0)),
            ("dress", &[(DRESS[0], 3, 0), (DRESS[1], 4, 0), (DRESS[2], 12, 0)], |c| c.dress(0)),
            ("destinations", &[(DESTINATIONS[0], 1, 0), (DESTINATIONS[1], 1, 0), (DESTINATIONS[2], 1, 0), (DESTINATIONS[3], 1, 0)], Controls::destinations),
            ("shower", &[(SHOWER[0], 1, 0), (SHOWER[1], 2, 0), (SHOWER[2], 7, 0)], Controls::shower),
        ];
        for (name, entries, check) in cases {
            let ask = |entries: &[(u32, u32, u32)]| {
                let mut controls = controls(&Title::new(entries));
                controls.tick(BASE);
                check(&mut controls)
            };
            assert!(ask(entries), "{name}");
            for n in 0..entries.len() {
                let mut other = entries.to_vec();
                other[n].0 = 1;
                assert!(!ask(&other), "{name} without control {n}");
            }
        }
    }

    #[test]
    fn getting_dressed_lasts_over_the_ticks_it_does_not_show_on() {
        let title = Title::new(&[(DRESS[0], 2, 0), (DRESS[1], 1, 0), (DRESS[2], 12, 0)]);
        let mut controls = controls(&title);
        controls.tick(BASE);
        assert!(controls.dress(1_000_000));
        title.entries.borrow_mut()[0].1 = 0;
        assert!(controls.dress(1_000_000 + DRESS_HOLD));
        assert!(!controls.dress(1_000_001 + DRESS_HOLD));
    }
}
