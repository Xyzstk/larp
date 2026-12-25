//! Words for the title's settings rows that the console build has no text
//! for, build 1.0.2.1 (addresses are offsets into the image).
//!
//! The rows of the mouse's sensitivity are in the console build, their labels
//! are not in its text databases. The title's lookup is hooked: a key that no
//! database has and that is one of [`KEYS`] gets an entry with our words, in
//! the layer's language. Every other answer is the title's.

use std::collections::HashMap;
use std::ffi::CString;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use larp_core::i18n;
use larp_loader::HookSet;

use crate::nativekbm::{Image, Part, guarded, on};

/// `0x37580d0(&db, key, raw, &found db) -> entry`: the text databases'
/// lookup (an invalid `db` = every loaded database, newest first; `0` when
/// none has the key). The text objects resolve their key through it
/// (`0xc3f5d0`, `0x375d28c`).
const TEXT_LOOKUP: usize = 0x0375_80d0;
const TEXT_LOOKUP_PROLOGUE: [u8; 6] = [0x41, 0x57, 0x41, 0x56, 0x41, 0x55];
const TEXT_LOOKUP_CODE: [u8; 0x3b] = [
    0x41, 0x57, 0x41, 0x56, 0x41, 0x55, 0x41, 0x54, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x78,
    0xc5, 0xf9, 0x7f, 0x74, 0x24, 0x60, 0x4c, 0x89, 0xce, 0x44, 0x89, 0xc5, 0x89, 0xd3, 0x48, 0x89,
    0xcf, 0x4d, 0x85, 0xc9, 0x74, 0x08, 0x48, 0x89, 0xf1, 0xe8, 0xb2, 0xb0, 0x25, 0xfd, 0x44, 0x8b,
    0x37, 0x44, 0x8b, 0x7f, 0x04, 0x44, 0x89, 0xf1, 0x44, 0x89, 0xfa,
];
/// `0xc3f5d0`'s call of it (`r8d` = 0, `r9` = the text object's database).
const TEXT_LOOKUP_CALLER: usize = 0x00c3_f5f0;
const TEXT_LOOKUP_CALLER_CODE: [u8; 0x10] = [
    0x48, 0x89, 0xd9, 0x89, 0xfa, 0x45, 0x31, 0xc0, 0x49, 0x89, 0xf1, 0xe8, 0xd0, 0x8a, 0xb1, 0x02,
];
/// A key that every language of the title has (its Display tab). Its entry
/// shows the class of the title's text entries: `{vtable, char* text}`.
const KNOWN_KEY: u32 = 0xc399_a717;
/// Every loaded database, as the title's own callers ask for it.
const ANY_DATABASE: u64 = 0xffff_ffff_0000_0000;

/// The rows' text keys and our words for them (locale keys).
const KEYS: [(u32, &str); 8] = [
    (0x1ceb_2258, "native_kbm.look_x.label"),
    (0x4075_6049, "native_kbm.look_x.about"),
    (0xa3e8_0da6, "native_kbm.look_y.label"),
    (0x0a18_1927, "native_kbm.look_y.about"),
    (0x28d0_6033, "native_kbm.aim_x.label"),
    (0xcd5e_3071, "native_kbm.aim_x.about"),
    (0x7ce2_d397, "native_kbm.aim_y.label"),
    (0x156c_b7a1, "native_kbm.aim_y.about"),
];

static IMAGE: Mutex<Option<Image>> = Mutex::new(None);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
/// The vtable of the title's text entries, once seen.
static VTABLE: AtomicUsize = AtomicUsize::new(0);
/// The entries made, by key and language. The title keeps pointers to them,
/// so they live as long as it does: at most one for each key and language.
static ENTRIES: Mutex<Option<HashMap<(u32, &'static str), usize>>> = Mutex::new(None);

type LookupFn = unsafe extern "C" fn(*mut u64, u32, u32, usize) -> usize;

/// A text entry of the title's class.
#[repr(C)]
struct Entry {
    vtable: usize,
    text: *const std::ffi::c_char,
}
const _: () = assert!(size_of::<Entry>() == 0x10 && std::mem::offset_of!(Entry, text) == 8);

fn words(key: u32) -> Option<&'static str> {
    let (_, name) = KEYS.iter().find(|(k, _)| *k == key)?;
    i18n::lookup(name)
}

/// The vtable of the title's text entries, learnt from one it has.
///
/// # Safety
/// `original` is the title's lookup, called where the title itself calls it.
unsafe fn entry_vtable(original: usize) -> Option<usize> {
    let known = VTABLE.load(Ordering::Acquire);
    if known != 0 {
        return Some(known);
    }
    let image = (*IMAGE.lock().unwrap_or_else(|e| e.into_inner()))?;
    let mut database = ANY_DATABASE;
    // SAFETY: the title's function with the arguments of its own callers; no
    // lock of ours is held.
    let entry = unsafe { std::mem::transmute::<usize, LookupFn>(original)(&mut database, KNOWN_KEY, 0, 0) };
    if entry == 0 {
        return None;
    }
    // SAFETY: the entry the title just gave, through a guarded copy.
    let vtable = unsafe { crate::memcheck::read::<usize>(entry) }?;
    if !(image.base..image.base + image.size).contains(&vtable) {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!("title texts: a text entry is not what was expected; the mouse's rows stay without words (said once)");
        });
        return None;
    }
    VTABLE.store(vtable, Ordering::Release);
    Some(vtable)
}

/// Our entry for `key`, made at its first use.
///
/// # Safety
/// As [`entry_vtable`].
unsafe fn entry_for(key: u32, original: usize) -> Option<usize> {
    let words = words(key)?;
    let at = (key, i18n::language());
    if let Some(&entry) = ENTRIES.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().get(&at) {
        return Some(entry);
    }
    // SAFETY: the caller's.
    let vtable = unsafe { entry_vtable(original) }?;
    let text = CString::new(words).ok()?;
    let mut entries = ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    // Another thread may have made it meanwhile: one entry, one leak.
    Some(*entries.get_or_insert_default().entry(at).or_insert_with(|| {
        std::ptr::from_mut(Box::leak(Box::new(Entry { vtable, text: text.into_raw() }))) as usize
    }))
}

/// In place of [`TEXT_LOOKUP`].
unsafe extern "C" fn lookup_hook(database: *mut u64, key: u32, raw: u32, found: usize) -> usize {
    let original = ORIGINAL.load(Ordering::Acquire);
    // SAFETY: the detour stored the title's function of this signature before
    // the hook could be reached.
    let entry = unsafe { std::mem::transmute::<usize, LookupFn>(original)(database, key, raw, found) };
    if entry != 0 || !on() || !KEYS.iter().any(|(k, _)| *k == key) {
        return entry;
    }
    let mut ours = 0;
    guarded(|| {
        // SAFETY: inside the title's own lookup, whose lock its nested calls
        // may take again.
        ours = unsafe { entry_for(key, original) }.unwrap_or(0);
    });
    ours
}

pub(crate) const PART: Part = Part { name: "title texts", plan, placed };

fn plan(_image: &Image, set: &mut HookSet) -> Result<(), String> {
    set.expect("the text lookup", TEXT_LOOKUP, &TEXT_LOOKUP_CODE);
    set.expect("a text object's call of it", TEXT_LOOKUP_CALLER, &TEXT_LOOKUP_CALLER_CODE);
    set.detour(
        "the text lookup",
        TEXT_LOOKUP,
        &TEXT_LOOKUP_PROLOGUE,
        &[],
        lookup_hook as *const () as usize,
        &ORIGINAL,
    );
    Ok(())
}

fn placed(image: &Image) {
    *IMAGE.lock().unwrap_or_else(|e| e.into_inner()) = Some(*image);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_has_words_in_our_catalog() {
        for (key, name) in KEYS {
            assert!(words(key).is_some_and(|w| !w.is_empty() && !w.contains('\0')), "{name}");
        }
        assert_eq!(words(KNOWN_KEY), None, "the title's own keys are not ours");
    }
}
