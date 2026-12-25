//! The title's fishing task reads one of the two sticks: the left one, or
//! the right one when a setting of its own is 1. Its reads of that stick get
//! the mouse's point; the setting and the other stick are left alone.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use larp_loader::HookSet;

use crate::nativekbm::{Image, Part, guarded, on};
use crate::triggerpressure::{
    ACTION_RECORDS, ACTION_RECORDS_COUNT, ActionRecords, RECORD_FLAGS, RECORD_HASH, RECORD_SIZE, RECORD_VALUES,
};

use super::{LEFT_X, LEFT_Y, X, Y};

const VALUE: usize = 0x0501_bc80;
const VALUE_CODE: [u8; 0x20] = [
    0x48, 0x83, 0xec, 0x28, 0x41, 0x89, 0xd0, 0x31, 0xd2, 0xe8, 0xb2, 0xc9, 0xd9, 0xff, 0xc5, 0xf8,
    0x2e, 0x05, 0x42, 0xb2, 0xfa, 0x00, 0x77, 0x13, 0xc5, 0xfa, 0x10, 0x0d, 0xa8, 0xb2, 0xfa, 0x00,
];
const NORMALIZE: usize = 0x04db_86a0;
const NORMALIZE_CODE: [u8; 0x20] = [
    0x0f, 0xb6, 0x51, 0x46, 0x44, 0x89, 0xc0, 0xc5, 0xf8, 0x57, 0xc0, 0x83, 0xe0, 0x08, 0xc1, 0xe8,
    0x03, 0x80, 0xf2, 0x01, 0x22, 0x51, 0x45, 0x08, 0xd0, 0xc5, 0xf8, 0x2e, 0xc1, 0x77, 0x1d, 0x44,
];
const SELECTOR: usize = 0x09aa_2be0;
const OPTIONS: usize = 0x0a9b_3f50;
/// A point older than this is not the player's hand any more.
const FRESH_US: u64 = 125_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Left,
    Right,
}

/// The title's image, once every hook is in.
static BASE: AtomicUsize = AtomicUsize::new(0);
/// The title's getter ([`VALUE`]), known before a hook can be placed: a call
/// site that could not be put back leads here also with the mode off.
static GETTER: AtomicUsize = AtomicUsize::new(0);
static START: LazyLock<Instant> = LazyLock::new(Instant::now);
/// The point's two values, and when and for which stick it was published (0:
/// there is none). One writer; any thread may clear the stamp.
static POINT: AtomicU64 = AtomicU64::new(0);
static STAMP: AtomicU64 = AtomicU64::new(0);

fn now() -> u64 {
    START.elapsed().as_micros() as u64 + 1
}

fn side_of(n: u8) -> Option<Side> {
    match n {
        0 => Some(Side::Left),
        1 => Some(Side::Right),
        _ => None,
    }
}

pub(crate) fn side() -> Option<Side> {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 {
        return None;
    }
    // SAFETY: a byte inside the image, checked by `plan` with the code that reads it.
    side_of(unsafe { ((base + SELECTOR) as *const u8).read_volatile() })
}

pub(crate) fn clear() {
    STAMP.store(0, Ordering::Release);
}

pub(crate) fn publish(side: Option<Side>, point: Option<[f32; 2]>) {
    let (Some(side), Some([x, y])) = (side, point) else {
        clear();
        return;
    };
    if !x.is_finite() || !y.is_finite() {
        clear();
        return;
    }
    let (x, y) = (x.clamp(-1.0, 1.0), y.clamp(-1.0, 1.0));
    // A reader that sees the new POINT cannot still validate the previous
    // stamp: clear first, then publish a new side/time only after the point.
    clear();
    POINT.store(
        u64::from(x.to_bits()) | (u64::from(y.to_bits()) << 32),
        Ordering::Release,
    );
    STAMP.store(
        (now() << 2) | if side == Side::Left { 1 } else { 2 },
        Ordering::Release,
    );
}

fn fresh(stamp: u64, side: Side, now: u64) -> bool {
    stamp & 3 == if side == Side::Left { 1 } else { 2 }
        && now >= stamp >> 2
        && now - (stamp >> 2) <= FRESH_US
}

fn point(side: Side) -> Option<[f32; 2]> {
    let stamp = STAMP.load(Ordering::Acquire);
    if stamp == 0
        || !fresh(stamp, side, now())
        || !crate::input_state::focused()
        || crate::modules::gameinput::host_pad_recent()
        || !crate::keymap::fishing_prompt_live()
    {
        return None;
    }
    let point = POINT.load(Ordering::Acquire);
    (STAMP.load(Ordering::Acquire) == stamp).then(|| {
        [
            f32::from_bits(point as u32),
            f32::from_bits((point >> 32) as u32),
        ]
    })
}

/// The action record `values` is part of; `None` for the title's default
/// value object or anything else that is not in the table.
fn record_of(values: usize, records: ActionRecords) -> Option<usize> {
    let diff = values.checked_sub(records.at.checked_add(RECORD_VALUES)?)?;
    let index = diff / RECORD_SIZE;
    (index != 0 && index < records.count && diff % RECORD_SIZE == 0).then(|| values - RECORD_VALUES)
}

#[derive(Clone, Copy)]
enum Read {
    LeftX,
    LeftY,
    RightX,
    RightY,
    ChosenX,
}

impl Read {
    /// (action hash, index in the mouse point, is this the task's
    /// current primary pair?). Other reads must leave the stock result.
    fn action(self, side: Side) -> (u32, usize, bool) {
        match self {
            Self::LeftX => (LEFT_X, 0, side == Side::Left),
            Self::LeftY => (LEFT_Y, 1, side == Side::Left),
            Self::RightX => (X, 0, side == Side::Right),
            Self::RightY => (Y, 1, side == Side::Right),
            Self::ChosenX => (if side == Side::Left { LEFT_X } else { X }, 0, true),
        }
    }
}

type Getter = unsafe extern "C" fn(usize, u32) -> f32;
type Normalizer = unsafe extern "C" fn(usize, f32, u32) -> f32;

fn task_value(
    side: Side,
    values: usize,
    options: u32,
    axis: f32,
    stock: f32,
    normalize: impl FnOnce(usize, f32, u32) -> f32,
) -> f32 {
    if side != Side::Left {
        return stock;
    }
    let native = normalize(values, axis, options);
    if native.is_finite() {
        native.clamp(-1.0, 1.0)
    } else {
        stock
    }
}

/// What the title's getter `stock` gave, or the mouse's point where this read
/// is the task's stick now.
fn read(base: usize, kind: Read, values: usize, options: u32, stock: f32) -> f32 {
    let Some(side) = side() else { return stock };
    let (expected, axis, primary) = kind.action(side);
    if !primary {
        return stock;
    }
    let Some(p) = point(side) else { return stock };
    // SAFETY: a global inside the image (`plan`), which the title writes only
    // outside its tasks.
    let current_options = unsafe { ((base + OPTIONS) as *const u32).read_volatile() };
    let Some(record) = ActionRecords::now(base).and_then(|records| record_of(values, records)) else {
        return stock;
    };
    // SAFETY: a record of the title's table, which the guarded copy may find gone.
    let (hash, flags) = unsafe {
        (crate::memcheck::read::<u32>(record + RECORD_HASH), crate::memcheck::read::<u8>(record + RECORD_FLAGS))
    };
    if hash != Some(expected) || flags.is_none_or(|f| f & 2 == 0) || options != current_options {
        return stock;
    }
    task_value(side, values, options, p[axis], stock, |values, axis, options| {
        // SAFETY: the title's normalizer (its bytes were compared) with the
        // record's values the title itself just passed to its getter.
        unsafe { std::mem::transmute::<usize, Normalizer>(base + NORMALIZE)(values, axis, options) }
    })
}

/// One of the task's calls of the getter [`VALUE`].
macro_rules! site {
    ($name:ident, $read:ident) => {
        unsafe extern "C" fn $name(values: usize, options: u32) -> f32 {
            // SAFETY: the callee this call had (its bytes were compared
            // before the call was led here), with its own arguments.
            let stock = unsafe { std::mem::transmute::<usize, Getter>(GETTER.load(Ordering::Acquire))(values, options) };
            if !on() {
                return stock;
            }
            let mut used = stock;
            guarded(|| used = read(BASE.load(Ordering::Acquire), Read::$read, values, options, stock));
            used
        }
    };
}
site!(input_ly, LeftY);
site!(input_lx, LeftX);
site!(input_ry, RightY);
site!(input_rx, RightX);
site!(gesture_ly, LeftY);
site!(gesture_ry, RightY);
site!(gesture_x, ChosenX);

const fn call(rva: usize) -> [u8; 5] {
    let [a, b, c, d] = ((VALUE as i64 - rva as i64 - 5) as i32).to_le_bytes();
    [0xe8, a, b, c, d]
}

/// The fishing task's reads of its stick.
pub(crate) const PART: Part = Part { name: "fishing reel", plan, placed };

fn plan(image: &Image, set: &mut HookSet) -> Result<(), String> {
    GETTER.store(image.base + VALUE, Ordering::Release);
    set.expect("the fishing task's value getter", VALUE, &VALUE_CODE);
    set.expect("the fishing task's normalizer", NORMALIZE, &NORMALIZE_CODE);
    set.expect("the fishing task's upper bound", 0x05fc_6ed8, &1.0f32.to_le_bytes());
    set.expect("the fishing task's lower bound", 0x05fc_6f48, &(-1.0f32).to_le_bytes());
    // The two places where the task compares the setting of its stick.
    set.expect("the fishing task's stick (input)", 0x02c6_cdc0, &[0x80, 0x3d, 0x19, 0x5e, 0xe3, 0x06, 0x00]);
    set.expect("the fishing task's stick (gesture)", 0x02c6_f2d5, &[0x80, 0x3d, 0x04, 0x39, 0xe3, 0x06, 0x01]);
    set.within("the action records", ACTION_RECORDS_COUNT, ACTION_RECORDS + 8 - ACTION_RECORDS_COUNT);
    set.within("the input options", OPTIONS, 4);
    set.within("the fishing task's setting", SELECTOR, 1);
    for (at, hook) in [
        (0x02c6_ccee, input_ly as *const () as usize),
        (0x02c6_cd30, input_lx as *const () as usize),
        (0x02c6_cd79, input_ry as *const () as usize),
        (0x02c6_cdbb, input_rx as *const () as usize),
        (0x02c6_f371, gesture_ly as *const () as usize),
        (0x02c6_f31d, gesture_ry as *const () as usize),
        (0x02c6_f3b3, gesture_x as *const () as usize),
    ] {
        set.call_site("a read of the fishing task", at, &call(at), hook);
    }
    Ok(())
}

fn placed(image: &Image) {
    BASE.store(image.base, Ordering::Release);
}

/// For tests that plan the part or set [`GETTER`].
#[cfg(test)]
pub(crate) static GETTER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    /// A call that could not be put back still gets the title's value while
    /// the mode is off.
    #[test]
    fn with_the_mode_off_the_task_reads_the_titles_value() {
        unsafe extern "C" fn title(values: usize, options: u32) -> f32 {
            values as f32 + options as f32
        }
        let _lock = GETTER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!on(), "no test turns the mode on");
        GETTER.store(title as *const () as usize, Ordering::Release);
        for hook in [input_ly, input_lx, input_ry, input_rx, gesture_ly, gesture_ry, gesture_x] {
            // SAFETY: the getter is `title`, which takes any numbers.
            assert_eq!(unsafe { hook(3, 4) }, 7.0);
        }
    }

    #[test]
    fn fishing_consumer_recognizes_only_primary_axis_and_valid_native_selection() {
        assert_eq!(side_of(0), Some(Side::Left));
        assert_eq!(side_of(1), Some(Side::Right));
        assert_eq!(side_of(2), None);
        assert_eq!(Read::LeftY.action(Side::Left), (LEFT_Y, 1, true));
        assert_eq!(Read::RightY.action(Side::Left), (Y, 1, false));
        assert_eq!(Read::LeftX.action(Side::Right), (LEFT_X, 0, false));
        assert_eq!(Read::RightX.action(Side::Right), (X, 0, true));
        assert_eq!(Read::ChosenX.action(Side::Left), (LEFT_X, 0, true));
        assert_eq!(Read::ChosenX.action(Side::Right), (X, 0, true));
    }

    #[test]
    fn fishing_task_value_keeps_native_options_gate_and_right_backend() {
        assert_eq!(
            task_value(Side::Left, 7, 0x28, -0.6, 0.9, |ptr, axis, options| {
                assert_eq!((ptr, axis, options), (7, -0.6, 0x28));
                0.3 // Native scale/inversion is authoritative.
            }),
            0.3
        );
        assert_eq!(
            task_value(Side::Left, 7, 0x00, 0.6, 0.9, |_, _, _| 0.0),
            0.0
        );
        assert_eq!(
            task_value(Side::Left, 7, 0x08, 0.6, 0.9, |_, _, _| -1.5),
            -1.0
        );
        assert_eq!(
            task_value(Side::Left, 7, 0x08, 0.6, 0.9, |_, _, _| f32::NAN),
            0.9
        );
        assert_eq!(
            task_value(Side::Right, 7, 0x08, 0.6, 0.9, |_, _, _| panic!()),
            0.9
        );
    }

    #[test]
    fn fishing_consumer_declines_default_values_unaligned_records_and_stale_points() {
        let table = |count| ActionRecords::checked(0x10_0000, count).expect("a table");
        let mapped = 0x10_0000 + 2 * RECORD_SIZE + RECORD_VALUES;
        assert_eq!(record_of(mapped, table(4)), Some(mapped - RECORD_VALUES));
        assert_eq!(record_of(mapped + 1, table(4)), None);
        assert_eq!(record_of(mapped, table(2)), None);
        assert_eq!(record_of(0x10_0000 + RECORD_VALUES, table(4)), None);
        assert_eq!(record_of(0x09ef_1230, table(4)), None);
        assert!(fresh(4000 << 2 | 1, Side::Left, 4100));
        assert!(!fresh(4000 << 2 | 1, Side::Right, 4100));
        assert!(!fresh(4000 << 2 | 1, Side::Left, 4001 + FRESH_US));
        assert!(!fresh(0, Side::Left, 0));
    }
}
