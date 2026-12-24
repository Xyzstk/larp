//! Fewer people and fewer cars in the city, for weak processors
//! (`LARP_CROWD_DENSITY`, `LARP_TRAFFIC_DENSITY`).
//!
//! The title multiplies its own settings, the time of day and what its
//! scripts ask for into a few densities, and reads each through a small
//! getter. The getters' results are scaled here
//! ([`larp_game::hooks::Population`]), so the title's own reductions, for
//! example a script that empties a street, still count on top.
//!
//! What a script creates itself does not pass these getters, and the people
//! a script reserves are taken off the title's budget before the share is
//! applied. Ambient people and parked cars do pass them, and a mission may
//! count on one of those; nothing here knows whether a mission runs.
//!
//! The profile for small graphics cards (`crate::settings::small_card`) asks
//! for half the cars unless `LARP_TRAFFIC_DENSITY` says otherwise.
//!
//! With neither variable set and that profile off no code of the title is
//! changed.
//!
//! The hooks are plain functions and may change every volatile register, which
//! the title's getters mostly leave alone. No caller relies on that: in build
//! 1.0.2.1 none of the 13 calls, two of the getters' through a jump, is
//! followed by a read of a volatile register or the flags, except the result in
//! `xmm0`, that was not written again first. Nor do those callers' own callers,
//! and no pointer to a getter exists. Another build needs this checked again.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use larp_game::hooks::{Function, Population};

const PEOPLE: &str = "LARP_CROWD_DENSITY";
const CARS: &str = "LARP_TRAFFIC_DENSITY";

/// The lowest share. The title rounds a placed group's head count times the
/// density to the nearest whole number, halves up: at one half a place for
/// one person keeps its person, below it every such place is empty. It also
/// reads a road density of 0 as "no traffic at all", which a share above 0
/// never makes of a density that was not 0.
const LEAST: f32 = 0.5;
const _: () = assert!((LEAST + 0.5) as i32 == 1);

/// The shares in force, as the floats' bits. 1 until every hook of the group
/// is in place, so a group placed in part changes nothing.
static PEOPLE_SHARE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());
static CARS_SHARE: AtomicU32 = AtomicU32::new(1.0_f32.to_bits());

/// The title's getters as they were.
static PED_BUDGET: AtomicUsize = AtomicUsize::new(0);
static PED_DENSITY: AtomicUsize = AtomicUsize::new(0);
static PLACED_PED_DENSITY: AtomicUsize = AtomicUsize::new(0);
static ROAD_DENSITY: AtomicUsize = AtomicUsize::new(0);
static PARKED_DENSITY: AtomicUsize = AtomicUsize::new(0);

/// What the title's getter returns, times the share.
fn scaled(original: &AtomicUsize, share: &AtomicU32) -> f32 {
    // Acquire: pairs with the Release store in `larp_loader::detour`, made
    // before the title's code could reach the hook.
    let getter = original.load(Ordering::Acquire);
    // SAFETY: the detour stored the getter's entry there before the hook
    // could be called; it takes nothing and returns a float.
    let density = unsafe { std::mem::transmute::<usize, extern "system" fn() -> f32>(getter)() };
    density * f32::from_bits(share.load(Ordering::Relaxed))
}

extern "system" fn ped_budget() -> f32 {
    scaled(&PED_BUDGET, &PEOPLE_SHARE)
}

extern "system" fn ped_density() -> f32 {
    scaled(&PED_DENSITY, &PEOPLE_SHARE)
}

extern "system" fn placed_ped_density() -> f32 {
    scaled(&PLACED_PED_DENSITY, &PEOPLE_SHARE)
}

extern "system" fn road_density() -> f32 {
    scaled(&ROAD_DENSITY, &CARS_SHARE)
}

extern "system" fn parked_density() -> f32 {
    scaled(&PARKED_DENSITY, &CARS_SHARE)
}

/// One getter to hook.
struct Getter {
    title: Function,
    hook: extern "system" fn() -> f32,
    original: &'static AtomicUsize,
}

fn people_getters(p: &Population) -> [Getter; 3] {
    [
        Getter { title: p.ped_budget, hook: ped_budget, original: &PED_BUDGET },
        Getter { title: p.ped_density, hook: ped_density, original: &PED_DENSITY },
        Getter { title: p.placed_ped_density, hook: placed_ped_density, original: &PLACED_PED_DENSITY },
    ]
}

fn cars_getters(p: &Population) -> [Getter; 2] {
    [
        Getter { title: p.road_density, hook: road_density, original: &ROAD_DENSITY },
        Getter { title: p.parked_density, hook: parked_density, original: &PARKED_DENSITY },
    ]
}

/// The share a variable's number asks for: `None` leaves the title alone
/// (unset, not a number, or 1 and above, since the title's own numbers are
/// the most there may be).
fn share(name: &str, asked: Option<f32>) -> Option<f32> {
    let asked = asked?;
    if asked.is_nan() {
        tracing::warn!("population: {name} is not a number, the game's own density is kept; use {LEAST} to 1");
        return None;
    }
    let share = asked.clamp(LEAST, 1.0);
    if share != asked {
        tracing::warn!("population: {name}={asked} is outside {LEAST} to 1, {share} is used (1 is the game's own density)");
    }
    (share < 1.0).then_some(share)
}

/// Reads the two variables, the small-card profile's share standing in for an
/// unset [`CARS`], and, for one that asks for less than the title's own
/// density, hooks the getters of the image at `base`, if it is a build we have
/// them for.
///
/// # Safety
/// `base` is the mapped title image with this BLAKE3 hash, and no title
/// thread runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    let people = share(PEOPLE, larp_core::switch::number(PEOPLE));
    let cars = share(CARS, larp_core::switch::number(CARS).or_else(crate::settings::small_card::cars));
    // SAFETY: forwarded from `install`'s contract.
    unsafe { place(people, cars, blake3_hex, base) };
}

/// [`install`] with the shares already read.
///
/// # Safety
/// As [`install`].
unsafe fn place(people: Option<f32>, cars: Option<f32>, blake3_hex: &str, base: usize) {
    if people.is_none() && cars.is_none() {
        return;
    }
    let Some(table) = larp_game::hooks::hooks(blake3_hex).and_then(|h| h.population.as_ref()) else {
        tracing::warn!("population: not for this build, {PEOPLE} and {CARS} do nothing");
        return;
    };
    // SAFETY: forwarded from `install`'s contract; the table is for this image.
    unsafe {
        place_group(PEOPLE, people, base, &people_getters(table), &PEOPLE_SHARE);
        place_group(CARS, cars, base, &cars_getters(table), &CARS_SHARE);
    }
}

/// Hooks one group's getters and says so in one line, or says why not.
///
/// # Safety
/// As [`install`], and the getters are functions of that image.
unsafe fn place_group(name: &str, wanted: Option<f32>, base: usize, getters: &[Getter], share: &AtomicU32) {
    let Some(wanted) = wanted else { return };
    // SAFETY: forwarded.
    match unsafe { hook_all(base, getters) } {
        Ok(()) => {
            // Relaxed: the title's threads start after this one is done here.
            share.store(wanted.to_bits(), Ordering::Relaxed);
            tracing::info!("population: {name}: {wanted} of the game's own density");
        }
        Err(why) => tracing::warn!("population: {name} does nothing: {why}"),
    }
}

/// Compares the bytes of every getter first, so that a group with one that
/// differs is left as it was, then hooks them.
///
/// # Safety
/// As [`place_group`].
unsafe fn hook_all(base: usize, getters: &[Getter]) -> Result<(), String> {
    for Getter { title, .. } in getters {
        // SAFETY: code of the mapped image, by contract.
        let found = unsafe { std::slice::from_raw_parts((base + title.rva) as *const u8, title.entry.len()) };
        if found != title.entry {
            return Err(format!("the game's code at title+{:#x} is not the expected one", title.rva));
        }
    }
    for Getter { title, hook, original } in getters {
        // SAFETY: a whole function of the image, checked above; no title
        // thread runs yet, and the hook has the getter's signature.
        unsafe { larp_loader::detour(base + title.rva, title.entry, title.rip_relative, *hook as usize, original) }
            .map_err(|e| format!("title+{:#x} was not hooked: {e}", title.rva))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READWRITE, PAGE_NOACCESS, VirtualAlloc};

    /// The hooks' statics are one set per process.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    const PAGE: usize = 0x1000;

    /// An address range laid out as the title's image, with only the five
    /// getters in it: each starts with the table's bytes and returns its own
    /// density. Never freed, since the detours' relays stay near it.
    struct Image {
        base: usize,
        table: &'static Population,
        _alone: MutexGuard<'static, ()>,
    }

    /// The densities, in the order of [`Image::getters`]; all different.
    const DENSITIES: [f32; 5] = [1.0, 0.75, 0.625, 0.875, 0.25];

    impl Image {
        fn new() -> Image {
            let alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
            for share in [&PEOPLE_SHARE, &CARS_SHARE] {
                share.store(1.0_f32.to_bits(), Ordering::Relaxed);
            }
            let table = larp_game::hooks::hooks(build()).and_then(|h| h.population.as_ref()).expect("the build's entry");
            // SAFETY: a fresh reservation, large enough for the title's image.
            let base = unsafe { VirtualAlloc(std::ptr::null(), 0xB07_0000, MEM_RESERVE, PAGE_NOACCESS) } as usize;
            assert_ne!(base, 0, "no address space for the image");
            let image = Image { base, table, _alone: alone };
            for (f, density) in image.getters().into_iter().zip(DENSITIES) {
                let mut code = f.entry.to_vec();
                if let [at] = f.rip_relative {
                    // vmovss xmm0, [rip+disp32]: the density goes where it points; then ret.
                    let disp = i32::from_le_bytes(f.entry[*at..at + 4].try_into().unwrap());
                    image.write((f.rva + at + 4).checked_add_signed(disp as isize).unwrap(), &density.to_le_bytes());
                } else {
                    // mov eax, density; vmovd xmm0, eax; add rsp, 48h (the entry's sub); ret.
                    code.push(0xB8);
                    code.extend(density.to_le_bytes());
                    code.extend([0xC5, 0xF9, 0x6E, 0xC0, 0x48, 0x83, 0xC4, 0x48]);
                }
                code.push(0xC3);
                image.write(f.rva, &code);
            }
            image
        }

        fn getters(&self) -> [Function; 5] {
            let t = self.table;
            [t.ped_budget, t.ped_density, t.placed_ped_density, t.road_density, t.parked_density]
        }

        fn write(&self, rva: usize, bytes: &[u8]) {
            let first = (self.base + rva) & !(PAGE - 1);
            let len = self.base + rva + bytes.len() - first;
            // SAFETY: pages of our reservation, committed (again) and then written.
            unsafe {
                assert!(!VirtualAlloc(first as *const _, len, MEM_COMMIT, PAGE_EXECUTE_READWRITE).is_null());
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), (self.base + rva) as *mut u8, bytes.len());
            }
        }

        /// The first bytes of each getter as they are now.
        fn code(&self) -> [Vec<u8>; 5] {
            self.getters().map(|f| {
                // SAFETY: committed by `new`.
                unsafe { std::slice::from_raw_parts((self.base + f.rva) as *const u8, f.entry.len()) }.to_vec()
            })
        }

        /// What a caller in the title gets from each getter.
        fn densities(&self) -> [f32; 5] {
            self.getters().map(|f| {
                // SAFETY: a whole function written by `new`, hooked or not.
                unsafe { std::mem::transmute::<usize, extern "system" fn() -> f32>(self.base + f.rva)() }
            })
        }

        fn place(&self, people: Option<f32>, cars: Option<f32>, build: &str) {
            // SAFETY: our own image, which no other thread runs.
            unsafe { place(people, cars, build, self.base) };
        }
    }

    fn build() -> &'static str {
        larp_game::KNOWN_BUILDS[0].blake3
    }

    #[test]
    fn a_share_only_lowers_and_not_below_one_half() {
        let of = |asked| share("LARP_TEST", asked);
        assert_eq!(of(None), None);
        assert_eq!(of(Some(0.75)), Some(0.75));
        assert_eq!(of(Some(0.5)), Some(0.5));
        for low in [0.49, 0.0, -1.0, f32::NEG_INFINITY] {
            assert_eq!(of(Some(low)), Some(0.5), "{low}");
        }
        for not_lower in [1.0, 1.5, 75.0, f32::INFINITY, f32::NAN] {
            assert_eq!(of(Some(not_lower)), None, "{not_lower}");
        }
    }

    #[test]
    fn each_variable_scales_its_own_getters() {
        let image = Image::new();
        assert_eq!(image.densities(), DENSITIES, "the image before any hook");
        image.place(Some(0.5), None, build());
        assert_eq!(image.densities(), [0.5, 0.375, 0.3125, 0.875, 0.25]);
        image.place(None, Some(0.75), build());
        assert_eq!(image.densities(), [0.5, 0.375, 0.3125, 0.65625, 0.1875]);
    }

    #[test]
    fn unset_or_another_build_changes_no_code() {
        let image = Image::new();
        let before = image.code();
        image.place(None, None, build());
        assert_eq!(image.code(), before, "unset");
        image.place(Some(0.5), Some(0.5), &"0".repeat(64));
        assert_eq!(image.code(), before, "another build");
        image.place(Some(0.5), Some(0.5), build());
        let after = image.code();
        assert!(after.iter().zip(&before).all(|(a, b)| a != b), "control: the build's own getters are hooked");
    }

    /// The last getter of the group differs: the ones before it stay too, and
    /// the other group is hooked.
    #[test]
    fn a_group_with_other_bytes_is_left_alone() {
        let image = Image::new();
        let other = image.table.placed_ped_density;
        // The address operand's low byte: still a load from the same page.
        image.write(other.rva + 4, &[other.entry[4] ^ 1]);
        let before = image.code();
        image.place(Some(0.5), Some(0.5), build());
        let after = image.code();
        assert_eq!(after[..3], before[..3]);
        assert_ne!(after[3], before[3]);
        assert_ne!(after[4], before[4]);
        assert_eq!(PEOPLE_SHARE.load(Ordering::Relaxed), 1.0_f32.to_bits());
        let densities = image.densities();
        assert_eq!(densities[..2], DENSITIES[..2]);
        assert_eq!(densities[3..], [0.4375, 0.125]);
    }
}
