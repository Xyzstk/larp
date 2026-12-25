//! Whether the player has a weapon chosen, build 1.0.2.1.
//!
//! On the pad "interact" and "aim from the vehicle" are two buttons; on the
//! mouse both want the right one. The title's contexts do not tell armed from
//! unarmed, its weapon component does, as `IS_PED_ARMED` (`0x4aa7ff0`) reads
//! it. The key table asks for it with `state:armed`: armed the button always
//! aims, unarmed it interacts.
//!
//! `crate::vehicle` tells whether anybody is armed too, but by the weapon in
//! hand, which a driver's is not until he aims.

use std::sync::atomic::{AtomicUsize, Ordering};

use larp_loader::HookSet;

use crate::input_state::ARMED;
use crate::memcheck::Plain;
use crate::nativekbm::{Image, Part};

/// The component of the weapons equipped per attach point.
const COMP_WEAPON: usize = 0x19;
/// In it: the item chosen for the main hand.
const CHOSEN_ITEM: u64 = 0x88;
/// In an item: the weapon's hash, and the way to its info.
const ITEM_HASH: u64 = 0x28;
const ITEM_OBJECT: u64 = 0x20;
const OBJECT_DATA: u64 = 0x28;
const DATA_INFO: u64 = 0x10;
/// In the info: the flag of a thing in the hand that is no weapon.
const INFO_FLAGS: u64 = 0x351;
const NOT_A_WEAPON: u8 = 0x80;
/// `joaat("weapon_unarmed")`: nothing chosen.
const WEAPON_UNARMED: u32 = 0xa271_9263;

/// The code that reads these fields: the component's getter and
/// `IS_PED_ARMED` as far as the flag.
const COMP_WEAPON_GETTER: usize = 0x050e_1520;
const COMP_WEAPON_GETTER_CODE: [u8; 0x4b] = [
    0x89, 0xc8, 0x25, 0x00, 0x00, 0x3e, 0x00, 0x3d, 0x00, 0x00, 0x06, 0x00, 0x75, 0x3a, 0x81, 0xe1,
    0xff, 0xff, 0x01, 0x00, 0x0f, 0xaf, 0x0d, 0x91, 0xd9, 0xad, 0x05, 0x48, 0x8b, 0x05, 0x96, 0xd9,
    0xad, 0x05, 0x83, 0xc1, 0x19, 0x0f, 0xb7, 0x04, 0x48, 0x48, 0x3d, 0xff, 0xff, 0x00, 0x00, 0x74,
    0x17, 0x48, 0x8b, 0x0d, 0x90, 0xd9, 0xad, 0x05, 0x48, 0x0f, 0xaf, 0x81, 0x98, 0x01, 0x00, 0x00,
    0x48, 0x03, 0x81, 0x90, 0x01, 0x00, 0x00, 0xc3, 0x31, 0xc0, 0xc3,
];
const IS_PED_ARMED: usize = 0x04aa_7ff0;
const IS_PED_ARMED_CODE: [u8; 0x5d] = [
    0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x28, 0x48, 0x85, 0xc9, 0x0f, 0x84, 0x92, 0x01,
    0x00, 0x00, 0x8b, 0x89, 0x9c, 0x00, 0x00, 0x00, 0x89, 0xd6, 0xe8, 0x11, 0x95, 0x63, 0x00, 0x48,
    0x85, 0xc0, 0x0f, 0x84, 0x7c, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x88, 0x88, 0x00, 0x00, 0x00, 0x48,
    0x85, 0xc9, 0x0f, 0x84, 0x6c, 0x01, 0x00, 0x00, 0x48, 0x8b, 0x41, 0x20, 0x48, 0x85, 0xc0, 0x0f,
    0x84, 0x5f, 0x01, 0x00, 0x00, 0x4c, 0x8b, 0x70, 0x28, 0x4d, 0x85, 0xf6, 0x0f, 0x84, 0x52, 0x01,
    0x00, 0x00, 0x49, 0x8b, 0x5e, 0x10, 0xf6, 0x83, 0x51, 0x03, 0x00, 0x00, 0x80,
];

static BASE: AtomicUsize = AtomicUsize::new(0);

/// The bits of the chosen weapon `hash` with its info's `flags`.
fn classify(hash: u32, flags: u8) -> u32 {
    let weapon = hash != 0 && hash != WEAPON_UNARMED && flags & NOT_A_WEAPON == 0;
    if weapon { ARMED } else { 0 }
}

/// A value of the title's memory, `None` where it is not readable now.
fn rd<T: Plain>(at: u64) -> Option<T> {
    let at = usize::try_from(at).ok().filter(|&a| a >= 0x1_0000)?;
    // SAFETY: an address the title's own structures hold, through a guarded
    // copy.
    unsafe { crate::memcheck::read(at) }
}

fn read(base: usize) -> Option<u32> {
    // SAFETY: `BASE` is set only for build 1.0.2.1.
    let weapons = unsafe { crate::vehicle::player_component(base, COMP_WEAPON) }?;
    let item = rd::<u64>(weapons + CHOSEN_ITEM)?;
    let info = [ITEM_OBJECT, OBJECT_DATA, DATA_INFO].into_iter().try_fold(item, |at, next| rd::<u64>(at.checked_add(next)?))?;
    Some(classify(rd(item.checked_add(ITEM_HASH)?)?, rd(info.checked_add(INFO_FLAGS)?)?))
}

/// Once per mapper update.
pub(crate) fn tick() {
    let base = BASE.load(Ordering::Acquire);
    if base != 0 {
        crate::input_state::set_player_bits(read(base).unwrap_or(0));
    }
}

pub(crate) const PART: Part = Part { name: "player state", plan, placed };

fn plan(_image: &Image, set: &mut HookSet) -> Result<(), String> {
    set.expect("the weapon component's getter", COMP_WEAPON_GETTER, &COMP_WEAPON_GETTER_CODE);
    set.expect("the title's armed test", IS_PED_ARMED, &IS_PED_ARMED_CODE);
    Ok(())
}

fn placed(image: &Image) {
    BASE.store(image.base, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_chosen_weapon_is_armed() {
        assert_eq!(classify(0x1234_5678, 0), ARMED);
        assert_eq!(classify(0x1234_5678, 0x7f), ARMED);
        assert_eq!(classify(0x1234_5678, NOT_A_WEAPON), 0, "a thing in the hand, no weapon");
        assert_eq!(classify(WEAPON_UNARMED, 0), 0);
        assert_eq!(classify(0, 0), 0);
        assert_eq!(WEAPON_UNARMED, crate::namehash::joaat("weapon_unarmed"));
    }
}
