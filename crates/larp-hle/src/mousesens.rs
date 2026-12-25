//! The title's own mouse sensitivity settings for the camera's mouse branch
//! (`crate::mouselook`), build 1.0.2.1 (addresses are offsets into the image).
//!
//! The settings block still has them, saved and loaded with the profile: look
//! and aim, horizontal and vertical, for third and first person, 0 to 20 with
//! 5 as the default. Three things are missing in the console build, and each
//! has a hook here:
//! - Nothing reads them. The camera's settings listener ([`LISTENER`]) copies
//!   the stick's sensitivities only; before it runs, the mouse's are read out
//!   of the same block, and their maximum with the title's own function.
//! - Their rows are hidden. A row's conditions are asked of [`CONDITION`],
//!   which answers "no" to "keyboard and mouse in use" (5) and to "first
//!   person there is" (0x1d). Both get a true answer, so the title shows the
//!   mouse's rows or the pad's. The rows' words come from `crate::titletext`.
//! - Whether the camera applies the look or the aim pair is only known in its
//!   sensitivity step ([`CAMERA_SENS`]), which is asked in passing
//!   ([`camera_aiming`]).

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

use larp_loader::HookSet;

use crate::nativekbm::{Image, Part, guarded, on};

/// One mouse member of the block: where it lies, its parser record and row
/// item, the structure it belongs to and its index there.
struct Member {
    name: &'static str,
    first_person: bool,
    aim: bool,
    vertical: bool,
    /// Offset in the settings block.
    at: usize,
    /// The structure's offset in the block (`0x1c477b0`'s base).
    structure_at: usize,
    /// The global holding the structure's runtime descriptor.
    structure: usize,
    /// The structure's static header (member offsets at `+0x12 + 4 * i`).
    header: usize,
    index: usize,
    /// The member's parser record (row item at `+0`, name hash at `+0x18`,
    /// type at `+0x1c`, default as a double at `+0x24`).
    record: usize,
    item: usize,
    hash: u32,
}

const THIRD: usize = 0x178;
const FIRST: usize = 0x1b8;
const THIRD_TYPE: usize = 0x06c3_3b40;
const FIRST_TYPE: usize = 0x06c3_38a0;
const THIRD_HEADER: usize = 0x06c3_3b48;
const FIRST_HEADER: usize = 0x06c3_38a8;

macro_rules! member {
    ($name:literal, $fp:expr, $aim:expr, $v:expr, $index:expr, $record:expr, $item:expr, $hash:expr) => {
        Member {
            name: $name,
            first_person: $fp,
            aim: $aim,
            vertical: $v,
            at: if $fp { FIRST } else { THIRD } + 0x10 + 4 * $index,
            structure_at: if $fp { FIRST } else { THIRD },
            structure: if $fp { FIRST_TYPE } else { THIRD_TYPE },
            header: if $fp { FIRST_HEADER } else { THIRD_HEADER },
            index: $index,
            record: $record,
            item: $item,
            hash: $hash,
        }
    };
}

/// Indices into [`MEMBERS`]: third person look H, V, aim H, V, then the
/// same for first person.
const MEMBERS: [Member; 8] = [
    member!("thirdPerson.mouseHorizontalLookSensitivity", false, false, false, 6, 0x06c3_3a61, 0x06c3_3918, 0xfbb6_b1ae),
    member!("thirdPerson.mouseVerticalLookSensitivity", false, false, true, 7, 0x06c3_3a8d, 0x06c3_3920, 0x3a90_a545),
    member!("thirdPerson.mouseAimHorizontalSensitivity", false, true, false, 8, 0x06c3_3ab9, 0x06c3_3928, 0x4f01_76b6),
    member!("thirdPerson.mouseAimVerticalSensitivity", false, true, true, 9, 0x06c3_3ae5, 0x06c3_3930, 0x316e_f516),
    member!("firstPerson.mouseHorizontalLookSensitivity", true, false, false, 6, 0x06c3_37c1, 0x06c3_3678, 0xfbb6_b1ae),
    member!("firstPerson.mouseVerticalLookSensitivity", true, false, true, 7, 0x06c3_37ed, 0x06c3_3680, 0x3a90_a545),
    member!("firstPerson.mouseAimHorizontalSensitivity", true, true, false, 8, 0x06c3_3819, 0x06c3_3688, 0x4f01_76b6),
    member!("firstPerson.mouseAimVerticalSensitivity", true, true, true, 9, 0x06c3_3845, 0x06c3_3690, 0x316e_f516),
];
/// joaat of the name as written (the parser's member names keep their case).
const fn joaat_exact(name: &str) -> u32 {
    let bytes = name.as_bytes();
    let mut h: u32 = 0;
    let mut i = 0;
    while i < bytes.len() {
        h = h.wrapping_add(bytes[i] as u32);
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
        i += 1;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}
const _: () = assert!(joaat_exact("mouseHorizontalLookSensitivity") == 0xfbb6_b1ae);
const _: () = assert!(joaat_exact("mouseVerticalLookSensitivity") == 0x3a90_a545);
const _: () = assert!(joaat_exact("mouseAimHorizontalSensitivity") == 0x4f01_76b6);
const _: () = assert!(joaat_exact("mouseAimVerticalSensitivity") == 0x316e_f516);
const _: () = assert!(MEMBERS[0].at == 0x1a0 && MEMBERS[3].at == 0x1ac && MEMBERS[4].at == 0x1e0 && MEMBERS[7].at == 0x1ec);

/// The default of the settings and the end of their range, until the title's
/// block was read.
const DEFAULT: u32 = 5;
const MAX: u32 = 20;
/// Parser member type `u32`.
const TYPE_U32: u8 = 6;
/// In a member's parser record.
const RECORD_HASH: usize = 0x18;
const RECORD_TYPE: usize = 0x1c;
const RECORD_DEFAULT: usize = 0x24;
/// The first member offset in a structure's header.
const HEADER_OFFSETS: usize = 0x12;

/// The camera's settings listener (`rcx` target, `rdx` old block, `r8` new).
const LISTENER: usize = 0x0593_6670;
/// `push r15; push r14; push r13` (whole instructions, the entry).
const LISTENER_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const LISTENER_CODE: [u8; 0x13] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x81, 0xec, 0x88, 0x00, 0x00, 0x00,
];
/// `mov eax, [r8 + 0x208]; mov rdi, r8; lea rbx, [r8 + 0x178]; mov rsi,
/// rcx; mov rdx, rbx`: the new block in `r8`, the third person structure.
const LISTENER_BLOCK: usize = 0x0593_66a1;
const LISTENER_BLOCK_CODE: [u8; 0x17] = [
    0x41, 0x8b, 0x80, 0x08, 0x02, 0x00, 0x00, 0x4c, 0x89, 0xc7, 0x49, 0x8d, 0x98, 0x78, 0x01, 0x00, 0x00, 0x48, 0x89,
    0xce, 0x48, 0x89, 0xda,
];
/// `mov r12, [0x6c33b40]` and `mov r15, [0x6c338a0]`: the two structures'
/// descriptors the listener passes to `0x1c477b0`.
const LISTENER_THIRD_REF: usize = 0x0593_6715;
const LISTENER_THIRD_REF_CODE: [u8; 7] = [0x4c, 0x8b, 0x25, 0x24, 0xd4, 0x2f, 0x01];
const LISTENER_FIRST_REF: usize = 0x0593_6868;
const LISTENER_FIRST_REF_CODE: [u8; 7] = [0x4c, 0x8b, 0x3d, 0x31, 0xd0, 0x2f, 0x01];
/// `lea rax, [0x5936670]; mov [0xa945080], rax; ret`: the registration.
const LISTENER_SET: usize = 0x0597_f990;
const LISTENER_SET_CODE: [u8; 0xf] =
    [0x48, 0x8d, 0x05, 0xd9, 0x6c, 0xfb, 0xff, 0x48, 0x89, 0x05, 0xe2, 0x56, 0xfc, 0x04, 0xc3];
/// `0x1c477b0(structure, base, field) -> i32`: the member's range maximum
/// (component `0x98d4ac4` of its item), -1 when none.
const RANGE_MAX: usize = 0x01c4_77b0;
const RANGE_MAX_CODE: [u8; 0x3b] = [
    0x56, 0x48, 0x83, 0xec, 0x20, 0xe8, 0x36, 0x00, 0x00, 0x00, 0xbe, 0xff, 0xff, 0xff, 0xff, 0x48, 0x85, 0xc0, 0x74,
    0x1f, 0x48, 0x8b, 0x40, 0x08, 0x48, 0x8b, 0x08, 0x48, 0x85, 0xc9, 0x74, 0x13, 0x8b, 0x15, 0xee, 0xd2, 0xc8, 0x07,
    0x48, 0x8b, 0x01, 0xff, 0x50, 0x08, 0x48, 0x85, 0xc0, 0x74, 0x02, 0x8b, 0x30, 0x89, 0xf0, 0x48, 0x83, 0xc4, 0x20,
    0x5e, 0xc3,
];
/// The settings manager's conditions `(manager, u8 id, block) -> bool`
/// (its `vt+0xf8`, `0x6194cc0`): `movzx eax, dl; xor esi, esi; dec eax;
/// cmp eax, 0x35; ja 0x22433b7; lea rcx, [0x674c4bc]; ...`.
const CONDITION: usize = 0x0224_3190;
/// `push rsi; push rdi; push rbx; sub rsp, 0x50`.
const CONDITION_PROLOGUE: [u8; 7] = [0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x50];
const CONDITION_CODE: [u8; 0x25] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x50, 0x0f, 0xb6, 0xc2, 0x31, 0xf6, 0xff, 0xc8, 0x83, 0xf8, 0x35, 0x0f, 0x87,
    0x10, 0x02, 0x00, 0x00, 0x48, 0x8d, 0x0d, 0x0e, 0x93, 0x50, 0x04, 0x48, 0x63, 0x04, 0x81, 0x48, 0x01, 0xc8,
];
/// Its "false" end (`and sil, 1; mov eax, esi; ...; ret`); the table's
/// entries (`table + i32`, constant .rdata) of conditions 5 and 0x1d both
/// point at it.
const CONDITION_FALSE: usize = 0x0224_33b7;
const CONDITION_FALSE_CODE: [u8; 0xe] = [0x40, 0x80, 0xe6, 0x01, 0x89, 0xf0, 0x48, 0x83, 0xc4, 0x50, 0x5b, 0x5f, 0x5e, 0xc3];
const CONDITION_TABLE: usize = 0x0674_c4bc;
/// Condition 5: keyboard+mouse in use (third person: mouse rows want 1,
/// pad rows 0). Condition 0x1d: the first-person section (every row of it
/// wants 1).
const COND_KBM: u8 = 5;
const COND_FIRST_PERSON: u8 = 0x1d;
/// The camera helper's sensitivity step (`rcx` = helper).
const CAMERA_SENS: usize = 0x009f_10b0;
/// `push r15; push r14; push r12`.
const CAMERA_SENS_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54];
const CAMERA_SENS_CODE: [u8; 9] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x54, 0x56, 0x57, 0x53];
/// `mov rax, [rsi + 0x48]; movzx ebx, word [rax + 0x20]; ...; mov r14, [rax
/// + 0x18]; ...; mov rdi, [r14 + r15]; mov eax, [rdi + 8]; cmp rax, 0xb`:
/// the metadata, its entry count and list, an entry's type.
const CAMERA_SENS_LOOP: usize = 0x009f_1176;
const CAMERA_SENS_LOOP_CODE: [u8; 0x45] = [
    0x48, 0x8b, 0x46, 0x48, 0x0f, 0xb7, 0x58, 0x20, 0x48, 0x85, 0xdb, 0x0f, 0x84, 0x51, 0x01, 0x00, 0x00, 0xc5, 0x62,
    0x2a, 0x15, 0xc5, 0x3f, 0xf5, 0x09, 0xc5, 0x62, 0x2a, 0x1d, 0xc1, 0x3f, 0xf5, 0x09, 0xc5, 0x7a, 0x10, 0x3d, 0x69,
    0xe6, 0x75, 0x05, 0x4c, 0x8b, 0x70, 0x18, 0xc1, 0xe3, 0x03, 0x45, 0x31, 0xff, 0x4c, 0x8d, 0x25, 0x0c, 0x42, 0xd7,
    0x05, 0x4b, 0x8b, 0x3c, 0x3e, 0x8b, 0x47, 0x08, 0x48, 0x83, 0xf8, 0x0b,
];
/// The entry type table: type 0 -> the look pair (`0x9f125d`), type 2 ->
/// the aim pair (`0x9f139d`).
const CAMERA_SENS_TABLE: usize = 0x0676_53bc;
/// The cases the two types lead to.
const CAMERA_LOOK_CASE: usize = 0x009f_125d;
const CAMERA_AIM_CASE: usize = 0x009f_139d;
const ENTRY_LOOK: u32 = 0;
const ENTRY_AIM: u32 = 2;

/// More entries than any camera's metadata has.
const MAX_ENTRIES: usize = 64;
const PAIR_NONE: u32 = 0;
const PAIR_LOOK: u32 = 1;
const PAIR_AIM: u32 = 2;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_LISTENER: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_CONDITION: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL_CAMERA: AtomicUsize = AtomicUsize::new(0);

/// A setting as the title applied it last.
struct Setting {
    value: AtomicU32,
    max: AtomicU32,
}

static SETTINGS: [Setting; MEMBERS.len()] =
    [const { Setting { value: AtomicU32::new(DEFAULT), max: AtomicU32::new(MAX) } }; MEMBERS.len()];

/// The pair the camera stepped last applies, and the frame of it.
static CAMERA_PAIR: AtomicU32 = AtomicU32::new(PAIR_NONE);
static CAMERA_FRAME: AtomicU64 = AtomicU64::new(0);

/// `value / max` as the title computes it for the stick.
fn share(value: u32, max: u32) -> f32 {
    (value as f32 / max.max(1) as f32).clamp(0.0, 1.0)
}

/// How far each slider is, 0 to 1: horizontal, then vertical.
pub(crate) fn sensitivity(aiming: bool, first_person: bool) -> [f32; 2] {
    [false, true].map(|vertical| {
        MEMBERS
            .iter()
            .zip(&SETTINGS)
            .find(|(m, _)| m.aim == aiming && m.first_person == first_person && m.vertical == vertical)
            .map_or(share(DEFAULT, MAX), |(_, s)| {
                share(s.value.load(Ordering::Relaxed), s.max.load(Ordering::Relaxed))
            })
    })
}

/// Whether the camera of this frame or the last applies the aim pair, as for
/// the stick; `None` when no camera was stepped lately.
pub(crate) fn camera_aiming() -> Option<bool> {
    let at = CAMERA_FRAME.load(Ordering::Relaxed);
    (at != 0 && larp_gpu::frame::current() <= at + 1).then(|| CAMERA_PAIR.load(Ordering::Relaxed) == PAIR_AIM)
}

type ListenerFn = unsafe extern "C" fn(usize, usize, usize) -> u64;
type RangeMaxFn = unsafe extern "C" fn(usize, usize, usize) -> i32;
type ConditionFn = unsafe extern "C" fn(usize, u32, usize) -> u64;
type CameraSensFn = unsafe extern "C" fn(usize) -> u64;

/// In place of [`LISTENER`].
unsafe extern "C" fn listener_hook(target: usize, old: usize, new: usize) -> u64 {
    if on() {
        guarded(|| read_block(new));
    }
    let original = ORIGINAL_LISTENER.load(Ordering::Acquire);
    // SAFETY: the detour stored the title's function of this signature before
    // the hook could be reached.
    unsafe { std::mem::transmute::<usize, ListenerFn>(original)(target, old, new) }
}

/// What the title read out of its block, or `None` for a value it never
/// writes there: the setting then stays as it was.
fn checked(value: u32, max: Option<u32>) -> Option<(u32, u32)> {
    let max = max.filter(|m| (1..=1000).contains(m)).unwrap_or(MAX);
    (value <= max).then_some((value, max))
}

/// Takes the mouse's settings out of the block the title applies.
fn read_block(block: usize) {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 || block == 0 {
        return;
    }
    let mut changed = false;
    for (m, setting) in MEMBERS.iter().zip(&SETTINGS) {
        // SAFETY: a member of the title's settings block and a global of its
        // image, through guarded copies.
        let (value, structure) = unsafe {
            (crate::memcheck::read::<u32>(block + m.at), crate::memcheck::read::<usize>(base + m.structure))
        };
        let max = structure.filter(|&s| s != 0).and_then(|structure| {
            // SAFETY: the title's function, checked when the hooks went in,
            // with the arguments its own listener gives it for the stick's
            // members of the same structure.
            let max = unsafe {
                std::mem::transmute::<usize, RangeMaxFn>(base + RANGE_MAX)(structure, block + m.structure_at, block + m.at)
            };
            u32::try_from(max).ok()
        });
        if let Some((value, max)) = value.and_then(|v| checked(v, max)) {
            changed |= setting.value.swap(value, Ordering::Relaxed) != value;
            setting.max.store(max, Ordering::Relaxed);
        }
    }
    if changed {
        let [look, aim] = [false, true].map(|aiming| sensitivity(aiming, false).map(|s| (s * 100.0).round()));
        tracing::info!(
            "mouse sensitivity: the title's settings, third person: look {} % / {} %, aim {} % / {} % (horizontal / vertical)",
            look[0], look[1], aim[0], aim[1]
        );
    }
}

/// The answer to condition `id`, `None` for one that is the title's.
fn answer(id: u8) -> Option<bool> {
    match id {
        COND_KBM => Some(crate::nativekbm::keyboard_mouse_in_use()),
        COND_FIRST_PERSON => Some(crate::firstperson::on()),
        _ => None,
    }
}

/// In place of [`CONDITION`]; `id` is the low byte.
unsafe extern "C" fn condition_hook(manager: usize, id: u32, block: usize) -> u64 {
    if on() && let Some(yes) = answer(id as u8) {
        return u64::from(yes);
    }
    let original = ORIGINAL_CONDITION.load(Ordering::Acquire);
    // SAFETY: as in `listener_hook`.
    unsafe { std::mem::transmute::<usize, ConditionFn>(original)(manager, id, block) }
}

/// The pair that entries of these types apply: the last one counts.
fn pair_of(types: impl Iterator<Item = u32>) -> u32 {
    types.fold(PAIR_NONE, |pair, kind| match kind {
        ENTRY_LOOK => PAIR_LOOK,
        ENTRY_AIM => PAIR_AIM,
        _ => pair,
    })
}

/// The pair the metadata of the camera `helper` applies.
fn helper_pair(helper: usize) -> Option<u32> {
    // SAFETY: the fields the title's step reads next, through guarded copies.
    unsafe {
        use crate::memcheck::read;
        let meta = read::<usize>(helper + 0x48).filter(|&m| m != 0)?;
        let count = usize::from(read::<u16>(meta + 0x20)?).min(MAX_ENTRIES);
        let list = read::<usize>(meta + 0x18).filter(|&l| l != 0)?;
        Some(pair_of((0..count).filter_map(|k| {
            let entry = read::<usize>(list + 8 * k).filter(|&e| e != 0)?;
            read::<u32>(entry + 8)
        })))
    }
}

/// In place of [`CAMERA_SENS`].
unsafe extern "C" fn camera_sens_hook(helper: usize) -> u64 {
    if on() {
        guarded(|| {
            if let Some(pair) = helper_pair(helper).filter(|&p| p != PAIR_NONE) {
                CAMERA_PAIR.store(pair, Ordering::Relaxed);
                CAMERA_FRAME.store(larp_gpu::frame::current(), Ordering::Relaxed);
            }
        });
    }
    let original = ORIGINAL_CAMERA.load(Ordering::Acquire);
    // SAFETY: as in `listener_hook`.
    unsafe { std::mem::transmute::<usize, CameraSensFn>(original)(helper) }
}

pub(crate) const PART: Part = Part { name: "mouse sensitivity", plan, placed };

/// The bytes of an entry of the jump table at `table` that leads to `to`: the
/// distance from the table.
fn table_entry(table: usize, to: usize) -> [u8; 4] {
    (to as i64 - table as i64).to_le_bytes()[..4].try_into().unwrap_or_default()
}

fn plan(image: &Image, set: &mut HookSet) -> Result<(), String> {
    set.expect("the camera's settings listener", LISTENER, &LISTENER_CODE);
    set.expect("the listener's block", LISTENER_BLOCK, &LISTENER_BLOCK_CODE);
    set.expect("the listener's third person settings", LISTENER_THIRD_REF, &LISTENER_THIRD_REF_CODE);
    set.expect("the listener's first person settings", LISTENER_FIRST_REF, &LISTENER_FIRST_REF_CODE);
    set.expect("the listener's registration", LISTENER_SET, &LISTENER_SET_CODE);
    set.expect("a setting's range", RANGE_MAX, &RANGE_MAX_CODE);
    set.within("the third person settings' structure", THIRD_TYPE, 8);
    set.within("the first person settings' structure", FIRST_TYPE, 8);
    for m in &MEMBERS {
        let item = image.base.checked_add(m.item).ok_or("the image's address")?;
        let offset = u32::try_from(m.at - m.structure_at).map_err(|e| e.to_string())?;
        set.expect(m.name, m.record, &item.to_le_bytes());
        set.expect(m.name, m.record + RECORD_HASH, &m.hash.to_le_bytes());
        set.expect(m.name, m.record + RECORD_TYPE, &[TYPE_U32]);
        set.expect(m.name, m.record + RECORD_DEFAULT, &f64::from(DEFAULT).to_le_bytes());
        set.expect(m.name, m.header + HEADER_OFFSETS + 4 * m.index, &offset.to_le_bytes());
    }
    set.expect("the settings' conditions", CONDITION, &CONDITION_CODE);
    set.expect("the conditions' \"no\"", CONDITION_FALSE, &CONDITION_FALSE_CODE);
    for id in [COND_KBM, COND_FIRST_PERSON] {
        // The title counts its conditions from 1.
        let at = CONDITION_TABLE + 4 * (usize::from(id) - 1);
        set.expect("the conditions' table", at, &table_entry(CONDITION_TABLE, CONDITION_FALSE));
    }
    set.expect("the camera's sensitivity step", CAMERA_SENS, &CAMERA_SENS_CODE);
    set.expect("the step's loop", CAMERA_SENS_LOOP, &CAMERA_SENS_LOOP_CODE);
    for (kind, case) in [(ENTRY_LOOK, CAMERA_LOOK_CASE), (ENTRY_AIM, CAMERA_AIM_CASE)] {
        let at = CAMERA_SENS_TABLE + 4 * kind as usize;
        set.expect("the step's table", at, &table_entry(CAMERA_SENS_TABLE, case));
    }
    set.detour(
        "the camera's settings listener",
        LISTENER,
        &LISTENER_PROLOGUE,
        &[],
        listener_hook as *const () as usize,
        &ORIGINAL_LISTENER,
    );
    set.detour(
        "the settings' conditions",
        CONDITION,
        &CONDITION_PROLOGUE,
        &[],
        condition_hook as *const () as usize,
        &ORIGINAL_CONDITION,
    );
    set.detour(
        "the camera's sensitivity step",
        CAMERA_SENS,
        &CAMERA_SENS_PROLOGUE,
        &[],
        camera_sens_hook as *const () as usize,
        &ORIGINAL_CAMERA,
    );
    Ok(())
}

fn placed(image: &Image) {
    BASE.store(image.base, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A hook that could not be taken out again leaves the conditions to the
    /// title while the mode is off.
    #[test]
    fn with_the_mode_off_the_title_answers_every_condition() {
        unsafe extern "C" fn title(manager: usize, id: u32, block: usize) -> u64 {
            (manager + block) as u64 + u64::from(id)
        }
        assert!(!on(), "no test turns the mode on");
        ORIGINAL_CONDITION.store(title as *const () as usize, Ordering::Release);
        for id in [COND_KBM, COND_FIRST_PERSON, 0] {
            // SAFETY: the original is `title`, which takes any numbers.
            assert_eq!(unsafe { condition_hook(1000, id.into(), 500) }, 1500 + u64::from(id));
        }
    }

    #[test]
    fn the_sliders_are_shares_of_their_range() {
        assert_eq!(share(5, 20), 0.25);
        assert_eq!(share(20, 20), 1.0);
        assert_eq!(share(0, 20), 0.0);
        assert_eq!(share(30, 20), 1.0);
        assert_eq!(share(3, 0), 1.0, "no range is no division by zero");
    }

    #[test]
    fn a_value_out_of_range_is_not_taken() {
        assert_eq!(checked(7, Some(20)), Some((7, 20)));
        assert_eq!(checked(7, Some(5)), None);
        assert_eq!(checked(7, None), Some((7, MAX)), "without a range the known one");
        assert_eq!(checked(7, Some(0)), Some((7, MAX)));
        assert_eq!(checked(u32::MAX, Some(u32::MAX)), None);
    }

    /// Each of the eight settings is reached by one question.
    #[test]
    fn every_setting_has_its_place() {
        let mut seen = std::collections::HashSet::new();
        for m in &MEMBERS {
            assert!(seen.insert((m.aim, m.first_person, m.vertical)), "{}", m.name);
            assert!((m.at - m.structure_at).is_multiple_of(4));
        }
        assert_eq!(seen.len(), 8);
    }

    #[test]
    fn the_last_pair_of_the_metadata_counts() {
        assert_eq!(pair_of([ENTRY_LOOK, 7].into_iter()), PAIR_LOOK);
        assert_eq!(pair_of([ENTRY_LOOK, ENTRY_AIM, 9].into_iter()), PAIR_AIM);
        assert_eq!(pair_of([1, 3].into_iter()), PAIR_NONE);
    }

    #[test]
    fn a_table_entry_is_the_way_from_the_table() {
        assert_eq!(i32::from_le_bytes(table_entry(0x100, 0x80)), -0x80);
        assert_eq!(i32::from_le_bytes(table_entry(0x80, 0x100)), 0x80);
    }

    #[test]
    fn other_conditions_are_the_titles() {
        assert_eq!(answer(4), None);
        assert_eq!(answer(0x1e), None);
        assert!(answer(COND_KBM).is_some() && answer(COND_FIRST_PERSON).is_some());
    }
}
