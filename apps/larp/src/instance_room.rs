//! A bound on the list of objects the title's visibility code fills each
//! frame. The list holds as many as the console needs. Its two appenders bump
//! the end with `lock xadd` and never compare it, and the end itself lies
//! right after the last entry: a frame that picks too many objects overwrites
//! it with an object pointer, and the sort that follows walks out of the list
//! and crashes. The bulk appender also claims a batch record in a table beside
//! it, and spins for good once that table is full.
//!
//! In front of both appenders, a hook compares the end and the count of
//! batches with a limit a little under the capacity. Under it the title's
//! own function runs; at it the append is left out for this frame, so the
//! objects past the limit are not drawn.
//!
//! The compare and the append are two steps, so threads that compared
//! together may all append: the room kept past the limit is for them.
//!
//! An append left out returns nothing, as the appenders do. The one for one
//! object (title+0x25E_6310) is called at +0x25E_6271 and +0x25E_62CA, and
//! both go on to a call of +0x4EF_D450, which sets RAX before it reads it.
//! The bulk one (+0x4F2_AAD0) does not set RAX for an empty batch. Its only
//! call is at +0x4F2_AA90, in a function that returns right after it, and
//! that one's only call, at +0x23E_01A9, is followed by `mov al, 1`. No
//! other call, jump or pointer to any of them is in the image. What else an
//! append left out skips is the object's flag for being picked this frame
//! (bit 1 of its byte +0x33), which is then rightly clear.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use larp_game::hooks::{Function, InstanceList};
use larp_loader::DetourError;

const SWITCH: &str = "LARP_INSTANCE_LIST_GUARD";

/// Threads that may append between one's compare and its append.
const THREADS: usize = 8;

/// The addresses and limits the hooks read, written before they are placed.
static END_AT: AtomicUsize = AtomicUsize::new(0);
static END_LIMIT: AtomicUsize = AtomicUsize::new(0);
static BATCHES_AT: AtomicUsize = AtomicUsize::new(0);
static BATCH_LIMIT: AtomicUsize = AtomicUsize::new(0);
/// The appenders as they were.
static ONE: AtomicUsize = AtomicUsize::new(0);
static MANY: AtomicUsize = AtomicUsize::new(0);

static REFUSED: AtomicU64 = AtomicU64::new(0);

/// Appends left out since the start, for the periodic heap report.
pub(crate) fn refused() -> u64 {
    REFUSED.load(Ordering::Relaxed)
}

/// The first address the end may not have reached for an append to go on, and
/// the count of batches likewise.
fn limits(list: &InstanceList, base: usize) -> Option<(usize, usize)> {
    let room = THREADS.checked_mul(list.most_at_once)?.checked_mul(list.entry)?;
    let end = list.end_at.checked_sub(room).filter(|&end| end > list.first)?;
    Some((base.checked_add(end)?, list.batches.checked_sub(THREADS).filter(|&n| n > 0)?))
}

/// Places the guard in the image of `size` bytes at `base`.
///
/// # Safety
/// The image is mapped and no title thread runs yet.
pub(crate) unsafe fn install(hash: &str, base: usize, size: usize) {
    const WITHOUT: &str = "a frame with too many objects may crash the title";
    if larp_core::switch::asked(SWITCH) == Some(false) {
        tracing::info!("instance list: no guard ({SWITCH})");
        return;
    }
    let Some(list) = larp_game::hooks::hooks(hash).and_then(|h| h.instance_list) else {
        tracing::warn!("instance list: no guard for this build: {WITHOUT}");
        return;
    };
    // SAFETY: by the contract.
    match unsafe { place(&list, base, size) } {
        Ok(()) => tracing::info!("instance list: guard placed on both appenders"),
        Err(e) => tracing::warn!("instance list: {e}: {WITHOUT}"),
    }
}

/// What an attempt to place the guard left behind.
#[derive(Debug)]
enum NotPlaced {
    None(String),
    /// The first hook is in place and works by itself.
    FirstOnly { second: DetourError, undo: DetourError },
}

impl std::fmt::Display for NotPlaced {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::None(why) => write!(f, "no guard ({why})"),
            Self::FirstOnly { second, undo } => {
                write!(f, "guard on the first appender only (the second: {second}; undoing the first: {undo})")
            }
        }
    }
}

/// Both hooks or neither, unless [`NotPlaced::FirstOnly`] says otherwise.
///
/// # Safety
/// As [`install`].
unsafe fn place(list: &InstanceList, base: usize, size: usize) -> Result<(), NotPlaced> {
    let checks = [(list.one.rva, list.one.entry, "one"), (list.many.rva, list.many.entry, "many")];
    // SAFETY: by the contract.
    let mismatches = unsafe { crate::hooks::verify_image_bytes(base, size, &checks) };
    if !mismatches.is_empty() {
        return Err(NotPlaced::None(mismatches.join("; ")));
    }
    if list.end_at.max(list.batches_at).checked_add(8).is_none_or(|end| end > size) {
        return Err(NotPlaced::None("the list is outside the image".into()));
    }
    let (end, batches) = limits(list, base).ok_or_else(|| NotPlaced::None("no room in the list".into()))?;
    END_AT.store(base + list.end_at, Ordering::Relaxed);
    END_LIMIT.store(end, Ordering::Relaxed);
    BATCHES_AT.store(base + list.batches_at, Ordering::Relaxed);
    BATCH_LIMIT.store(batches, Ordering::Relaxed);
    // SAFETY: both places were checked above, and no title thread runs yet.
    unsafe {
        both(
            base,
            [(&list.one, one as *const () as usize, &ONE), (&list.many, many as *const () as usize, &MANY)],
            larp_loader::patch,
        )
    }
}

/// Writes the second byte string over the first at an address.
type Patch = unsafe fn(usize, &[u8], &[u8]) -> Result<(), DetourError>;

/// Places two hooks, and takes the first away with `undo` if the second
/// fails.
///
/// # Safety
/// Each function starts with whole instructions as its `entry` says, its hook
/// keeps every argument and the stack and jumps on to it, and no thread runs
/// either yet.
unsafe fn both(base: usize, hooks: [(&Function, usize, &AtomicUsize); 2], undo: Patch) -> Result<(), NotPlaced> {
    let place = |(f, to, original): (&Function, usize, &AtomicUsize)| {
        // SAFETY: by the contract.
        unsafe { larp_loader::detour(base + f.rva, f.entry, f.rip_relative, to, original) }
    };
    let [first, second] = hooks;
    place(first).map_err(|e| NotPlaced::None(e.to_string()))?;
    let Err(e) = place(second) else { return Ok(()) };
    let (at, entry) = (base + first.0.rva, first.0.entry);
    // A copy: `undo` writes over the bytes themselves.
    // SAFETY: the bytes the hook was just written over, which were `entry`.
    let hooked = unsafe { std::slice::from_raw_parts(at as *const u8, entry.len()) }.to_vec();
    // SAFETY: as above.
    match unsafe { undo(at, &hooked, entry) } {
        Ok(()) => Err(NotPlaced::None(e.to_string())),
        Err(undo) => Err(NotPlaced::FirstOnly { second: e, undo }),
    }
}

/// In front of the appender of one object. Only RAX and the flags change,
/// which hold nothing at a function's entry, so its arguments need not be
/// known.
#[unsafe(naked)]
extern "system" fn one() {
    core::arch::naked_asm!(
        "mov rax, [rip + {end_at}]",
        "mov rax, [rax]",
        "cmp rax, [rip + {end_limit}]",
        "jae {full}",
        "jmp [rip + {original}]",
        end_at = sym END_AT,
        end_limit = sym END_LIMIT,
        full = sym full,
        original = sym ONE,
    )
}

/// In front of the appender of a batch, as [`one`].
#[unsafe(naked)]
extern "system" fn many() {
    core::arch::naked_asm!(
        "mov rax, [rip + {end_at}]",
        "mov rax, [rax]",
        "cmp rax, [rip + {end_limit}]",
        "jae {full}",
        "mov rax, [rip + {batches_at}]",
        "mov eax, [rax]",
        "cmp rax, [rip + {batch_limit}]",
        "jae {full}",
        "jmp [rip + {original}]",
        end_at = sym END_AT,
        end_limit = sym END_LIMIT,
        batches_at = sym BATCHES_AT,
        batch_limit = sym BATCH_LIMIT,
        full = sym full,
        original = sym MANY,
    )
}

/// An append left out: returns to the appender's caller.
extern "system" fn full() {
    static SAID: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
    let refused = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    if let Ok(mut said) = SAID.try_lock()
        && said.is_none_or(|at| at.elapsed().as_secs() >= 60)
    {
        *said = Some(Instant::now());
        tracing::warn!(refused, "instance list: full, some objects are not drawn this frame");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    const HASH: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

    fn list() -> InstanceList {
        larp_game::hooks::hooks(HASH).unwrap().instance_list.unwrap()
    }

    #[test]
    fn the_limits_leave_room_for_threads_that_compared_together() {
        let l = list();
        let base = 0x1_4000_0000;
        let (end, batches) = limits(&l, base).unwrap();
        assert_eq!((base + l.end_at - end) / l.entry, 8 * 320);
        assert_eq!((end - base - l.first) / l.entry, 44_940);
        assert_eq!(batches, 5_492);
        assert!(limits(&InstanceList { first: l.end_at, ..l }, base).is_none());
        assert!(limits(&InstanceList { batches: 8, ..l }, base).is_none());
    }

    /// Appenders as the title's: the first bytes of each, then `lock xadd` of
    /// what the call appends, with no compare.
    #[test]
    fn appends_stop_at_the_limit_and_pass_their_arguments_under_it() {
        const SIZE: usize = 0x10_0000;
        let real = list();
        let l = InstanceList {
            one: Function { rva: 0x100, ..real.one },
            many: Function { rva: 0x200, ..real.many },
            first: 0x1000,
            end_at: 0x1000 + 4000 * 32,
            batches_at: 0x8_0000,
            batches: 20,
            ..real
        };
        // SAFETY: this test owns the memory, writes whole functions into it
        // and calls them on this thread only; the appends stay inside it.
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), SIZE, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
            assert_ne!(base, 0);
            let write = |rva: usize, code: &[u8]| std::ptr::copy_nonoverlapping(code.as_ptr(), (base + rva) as *mut u8, code.len());
            let end = (base + l.end_at) as *mut usize;
            let count = (base + l.batches_at) as *mut u32;
            let seen = (base + 0x9_0000) as *mut usize;
            // The appenders return nothing, so each stores its RCX in `seen`.
            let store = |code: &mut Vec<u8>| {
                // mov rax, seen; mov [rax], rcx.
                code.extend([0x48, 0xB8]);
                code.extend((seen as usize).to_le_bytes());
                code.extend([0x48, 0x89, 0x08]);
            };
            // push rsi, rdi, rbx; mov eax, 32; then mov rdx, end; lock xadd [rdx], rax; the store.
            let mut code = l.one.entry.to_vec();
            code.extend([0x48, 0xBA]);
            code.extend((end as usize).to_le_bytes());
            code.extend([0xF0, 0x48, 0x0F, 0xC1, 0x02]);
            store(&mut code);
            code.extend([0x5B, 0x5F, 0x5E, 0xC3]);
            write(l.one.rva, &code);
            // push rsi, rdi, rbx; sub rsp, 32; then mov rax, rdx; shl rax, 5;
            // mov r8, end; lock xadd [r8], rax; mov r8, count; lock inc dword [r8]; the store.
            let mut code = l.many.entry.to_vec();
            code.extend([0x48, 0x89, 0xD0, 0x48, 0xC1, 0xE0, 0x05, 0x49, 0xB8]);
            code.extend((end as usize).to_le_bytes());
            code.extend([0xF0, 0x49, 0x0F, 0xC1, 0x00, 0x49, 0xB8]);
            code.extend((count as usize).to_le_bytes());
            code.extend([0xF0, 0x41, 0xFF, 0x00]);
            store(&mut code);
            code.extend([0x48, 0x83, 0xC4, 0x20, 0x5B, 0x5F, 0x5E, 0xC3]);
            write(l.many.rva, &code);
            *end = base + l.first;

            assert!(place(&l, base, l.end_at).is_err(), "the end is past the image");
            place(&l, base, SIZE).unwrap();
            FlushInstructionCache(GetCurrentProcess(), base as *const _, SIZE);
            let one: extern "system" fn(usize) = std::mem::transmute(base + l.one.rva);
            let many: extern "system" fn(usize, usize) = std::mem::transmute(base + l.many.rva);
            let entries = move || (*end - base - l.first) / 32;

            // 4000 entries less 8 threads of 320: 1440.
            one(41);
            assert_eq!(*seen, 41);
            many(42, 320);
            assert_eq!(*seen, 42);
            assert_eq!((entries(), *count), (321, 1));
            for _ in 0..5_000 {
                one(41);
            }
            assert_eq!(entries(), 1440);
            assert_eq!(refused(), 5_000 - (1440 - 321));
            one(43);
            many(44, 320);
            assert_eq!(*seen, 41, "neither appender ran");
            assert_eq!((entries(), *count), (1440, 1));
            // The next frame starts over; now the batches run out first.
            *end = base + l.first;
            for _ in 0..50 {
                many(42, 1);
            }
            assert_eq!((entries(), *count), (11, 12));
            one(45);
            assert_eq!(*seen, 45, "one object needs no batch");
            assert_ne!(VirtualFree(base as *mut _, 0, MEM_RELEASE), 0);
        }
    }

    /// Two functions on memory of this test's own, the second of which cannot
    /// be hooked: its displacement lies outside its bytes. Returns the error
    /// and whether each function has its old bytes.
    fn second_hook_fails(undo: Patch) -> (NotPlaced, [bool; 2]) {
        const SIZE: usize = 0x1000;
        let real = list();
        let first = Function { rva: 0x100, ..real.one };
        let second = Function { rva: 0x200, rip_relative: &[4], ..real.many };
        // SAFETY: this test owns the memory and never runs what is in it.
        unsafe {
            let base = VirtualAlloc(std::ptr::null(), SIZE, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE) as usize;
            assert_ne!(base, 0);
            let code = |f: &Function| std::slice::from_raw_parts_mut((base + f.rva) as *mut u8, f.entry.len());
            for f in [&first, &second] {
                code(f).copy_from_slice(f.entry);
            }
            let originals = [const { AtomicUsize::new(0) }; 2];
            let hook = one as *const () as usize;
            let e = both(base, [(&first, hook, &originals[0]), (&second, hook, &originals[1])], undo).unwrap_err();
            assert_ne!(originals[0].load(Ordering::Relaxed), 0, "the first hook was placed");
            let old = [&first, &second].map(|f| code(f) == f.entry);
            assert_ne!(VirtualFree(base as *mut _, 0, MEM_RELEASE), 0);
            (e, old)
        }
    }

    /// The bytes the undo compares must not be the ones it writes.
    #[test]
    fn the_undo_is_given_a_copy_of_the_hooked_bytes() {
        unsafe fn apart(at: usize, old: &[u8], new: &[u8]) -> Result<(), DetourError> {
            assert!(!(at..at + old.len()).contains(&(old.as_ptr() as usize)));
            // SAFETY: by the caller's contract.
            unsafe { larp_loader::patch(at, old, new) }
        }
        let (e, old) = second_hook_fails(apart);
        assert!(matches!(e, NotPlaced::None(_)));
        assert_eq!(old, [true, true]);
    }

    #[test]
    fn a_second_hook_that_fails_takes_the_first_away() {
        let (e, old) = second_hook_fails(larp_loader::patch);
        assert!(matches!(e, NotPlaced::None(_)), "{e}");
        assert!(e.to_string().starts_with("no guard ("), "{e}");
        assert_eq!(old, [true, true]);
    }

    #[test]
    fn a_first_hook_that_cannot_be_taken_away_is_reported_as_placed() {
        unsafe fn fails(at: usize, _: &[u8], _: &[u8]) -> Result<(), DetourError> {
            Err(DetourError::Protect(at))
        }
        let (e, old) = second_hook_fails(fails);
        let NotPlaced::FirstOnly { second, undo } = &e else { panic!("{e}") };
        assert!(matches!((second, undo), (DetourError::Displacement(4), DetourError::Protect(_))));
        assert!(e.to_string().starts_with("guard on the first appender only ("), "{e}");
        assert_eq!(old, [false, true]);
    }
}
