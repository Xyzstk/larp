//! A set of hooks and patches that goes in whole or not at all.
//!
//! A feature made of many hooks must not run with some of them: the ones
//! that are there rely on the others. Here every byte the feature relies on
//! is named first ([`HookSet::expect`], and the displaced bytes of each hook);
//! [`HookSet::place`] compares all of them before it writes anything, and a
//! hook that cannot be placed takes out the ones before it.

use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;

use crate::detour::{DetourError, call_site, detour, patch};

/// The length of a `call rel32`.
const CALL_LEN: usize = 5;

#[derive(Debug, thiserror::Error)]
pub enum HookSetError {
    /// The code or data is not what the feature was written for.
    #[error("{what} at {at:#x} is not what the hooks were written for")]
    Unexpected { what: &'static str, at: usize },
    /// The address range does not lie in the image.
    #[error("{what} at {at:#x} does not lie in the image")]
    Outside { what: &'static str, at: usize },
    /// Two hooks of the set displace the same bytes.
    #[error("{what} and {other} want the same bytes at {at:#x}")]
    Overlap { what: &'static str, other: &'static str, at: usize },
    /// A hook could not be placed; the ones before it are out again.
    #[error("{what}: {source}")]
    NotPlaced { what: &'static str, source: DetourError },
    /// As [`HookSetError::NotPlaced`], and a hook placed before it could not
    /// be taken out either.
    #[error("{what}: {source}; {left} of the hooks before it could not be taken out")]
    Stuck { what: &'static str, source: DetourError, left: usize },
}

enum Kind {
    Detour { rip_relative: &'static [usize], hook: usize, original: &'static AtomicUsize },
    Call { hook: usize },
    Patch { new: Vec<u8> },
}

struct Hook {
    what: &'static str,
    /// The offset in the image.
    at: usize,
    old: Vec<u8>,
    kind: Kind,
}

struct Expected {
    what: &'static str,
    at: usize,
    bytes: Vec<u8>,
}

/// Memory of the image a feature uses, whose content is not known.
struct Within {
    what: &'static str,
    at: usize,
    len: usize,
}

/// Hooks to place together. Every `at` is an offset in the image given to
/// [`HookSet::place`].
#[derive(Default)]
pub struct HookSet {
    expected: Vec<Expected>,
    within: Vec<Within>,
    hooks: Vec<Hook>,
}

impl HookSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// The image must hold `bytes` at `at`, or nothing is placed.
    pub fn expect(&mut self, what: &'static str, at: usize, bytes: &[u8]) {
        self.expected.push(Expected { what, at, bytes: bytes.to_vec() });
    }

    /// The image must reach over `[at, at + len)`, or nothing is placed: for
    /// data of the title that has no known value yet.
    pub fn within(&mut self, what: &'static str, at: usize, len: usize) {
        self.within.push(Within { what, at, len });
    }

    /// A [`detour`] of the function at `at`.
    pub fn detour(
        &mut self,
        what: &'static str,
        at: usize,
        displaced: &[u8],
        rip_relative: &'static [usize],
        hook: usize,
        original: &'static AtomicUsize,
    ) {
        self.hooks.push(Hook {
            what,
            at,
            old: displaced.to_vec(),
            kind: Kind::Detour { rip_relative, hook, original },
        });
    }

    /// A [`call_site`] at `at`.
    pub fn call_site(&mut self, what: &'static str, at: usize, old: &[u8; CALL_LEN], hook: usize) {
        self.hooks.push(Hook { what, at, old: old.to_vec(), kind: Kind::Call { hook } });
    }

    /// A [`patch`] at `at`.
    pub fn patch(&mut self, what: &'static str, at: usize, old: &[u8], new: &[u8]) {
        self.hooks.push(Hook { what, at, old: old.to_vec(), kind: Kind::Patch { new: new.to_vec() } });
    }

    /// How many hooks and patches the set holds.
    pub fn len(&self) -> usize {
        self.hooks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    /// The places where two entries of the set want different bytes: a set
    /// with one can never go in. For tests of a feature's tables.
    pub fn conflicts(&self) -> Vec<String> {
        let mut bytes: HashMap<usize, (u8, &'static str)> = HashMap::new();
        let mut found = Vec::new();
        let wanted = self
            .expected
            .iter()
            .map(|e| (e.what, e.at, &e.bytes))
            .chain(self.hooks.iter().map(|h| (h.what, h.at, &h.old)));
        for (what, at, wants) in wanted {
            for (i, &byte) in wants.iter().enumerate() {
                let (other, first) = *bytes.entry(at + i).or_insert((byte, what));
                if other != byte {
                    found.push(format!("{first} and {what} at {:#x}", at + i));
                    break;
                }
            }
        }
        found
    }

    /// Compares everything the set relies on with the image, writing nothing.
    ///
    /// # Safety
    /// `[base, base + size)` is a mapped, readable image.
    pub unsafe fn check(&self, base: usize, size: usize) -> Result<(), HookSetError> {
        let wanted = self
            .expected
            .iter()
            .map(|e| (e.what, e.at, &e.bytes))
            .chain(self.hooks.iter().map(|h| (h.what, h.at, &h.old)));
        for (what, at, bytes) in wanted {
            if at.checked_add(bytes.len()).is_none_or(|end| end > size) {
                return Err(HookSetError::Outside { what, at });
            }
            // SAFETY: inside the image (just checked), which is readable by contract.
            if unsafe { std::slice::from_raw_parts((base + at) as *const u8, bytes.len()) } != bytes.as_slice() {
                return Err(HookSetError::Unexpected { what, at });
            }
        }
        if let Some(w) = self.within.iter().find(|w| w.at.checked_add(w.len).is_none_or(|end| end > size)) {
            return Err(HookSetError::Outside { what: w.what, at: w.at });
        }
        let mut order: Vec<&Hook> = self.hooks.iter().collect();
        order.sort_by_key(|h| h.at);
        for pair in order.windows(2) {
            if pair[0].at + pair[0].old.len() > pair[1].at {
                return Err(HookSetError::Overlap { what: pair[0].what, other: pair[1].what, at: pair[1].at });
            }
        }
        Ok(())
    }

    /// Places every hook, or none: all bytes are compared first
    /// ([`HookSet::check`]), and when one hook fails the ones placed before
    /// it are taken out again.
    ///
    /// # Safety
    /// `[base, base + size)` is the mapped image. Each detour, call and
    /// patch of the set meets the contract of [`detour`], [`call_site`] and
    /// [`patch`]; no thread runs the image's code until this returns.
    pub unsafe fn place(self, base: usize, size: usize) -> Result<Placed, HookSetError> {
        // SAFETY: the image, by contract.
        unsafe { self.check(base, size) }?;
        let mut placed = Placed { undo: Vec::with_capacity(self.hooks.len()) };
        for hook in &self.hooks {
            let target = base + hook.at;
            // SAFETY: this function's contract, hook by hook; the bytes are
            // compared again by each of the three.
            let done = unsafe {
                match &hook.kind {
                    Kind::Detour { rip_relative, hook: to, original } => {
                        detour(target, &hook.old, rip_relative, *to, original)
                    }
                    Kind::Call { hook: to } => match <&[u8; CALL_LEN]>::try_from(hook.old.as_slice()) {
                        Ok(old) => call_site(target, old, *to),
                        Err(_) => Err(DetourError::Length(hook.old.len())),
                    },
                    Kind::Patch { new } => patch(target, &hook.old, new),
                }
            };
            match done {
                Ok(()) => {
                    // SAFETY: the bytes just written, inside the image.
                    let new = unsafe { std::slice::from_raw_parts(target as *const u8, hook.old.len()) }.to_vec();
                    placed.undo.push(Undo { what: hook.what, target, old: hook.old.clone(), new });
                }
                Err(source) => {
                    // SAFETY: no thread runs the image's code yet, by contract.
                    let left = unsafe { placed.take_out() };
                    return Err(if left == 0 {
                        HookSetError::NotPlaced { what: hook.what, source }
                    } else {
                        HookSetError::Stuck { what: hook.what, source, left }
                    });
                }
            }
        }
        Ok(placed)
    }
}

struct Undo {
    what: &'static str,
    target: usize,
    old: Vec<u8>,
    new: Vec<u8>,
}

/// The hooks a [`HookSet`] placed. Dropping it leaves them in.
#[must_use = "dropping it leaves the hooks in and gives up the way to take them out"]
pub struct Placed {
    undo: Vec<Undo>,
}

impl Placed {
    pub fn len(&self) -> usize {
        self.undo.len()
    }

    pub fn is_empty(&self) -> bool {
        self.undo.is_empty()
    }

    /// Takes every hook out, the last one first, and gives how many had to
    /// stay (their bytes are no longer the ones written here, or the page
    /// could not be made writable). A detour's copy of the displaced
    /// instructions stays callable.
    ///
    /// # Safety
    /// No thread runs the image's code: a thread inside the bytes put back,
    /// or inside a hook, would go on in code that changed under it.
    pub unsafe fn take_out(&mut self) -> usize {
        let mut left = 0;
        while let Some(undo) = self.undo.pop() {
            // SAFETY: title code this set wrote; `patch` compares `new`
            // before it puts `old` back, and no thread runs it by contract.
            if let Err(error) = unsafe { patch(undo.target, &undo.new, &undo.old) } {
                tracing::warn!(what = undo.what, %error, "hook set: a hook could not be taken out");
                left += 1;
            }
        }
        left
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::sync::atomic::Ordering;

    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_EXECUTE_READWRITE, VirtualAlloc, VirtualFree,
    };

    use super::*;

    const SIZE: usize = 0x1000;
    /// `mov eax, imm32; ret`, padded.
    const fn returns(value: u8) -> [u8; 8] {
        [0xb8, value, 0, 0, 0, 0xc3, 0xcc, 0xcc]
    }

    extern "C" fn hooked() -> u32 {
        99
    }

    /// A page of code standing in for the image: functions returning 1 and
    /// 2 at 0x100 and 0x200, and one at 0x300 that calls the first.
    struct Page(usize);

    impl Page {
        fn new() -> Self {
            // SAFETY: a fresh allocation of our own.
            let at = unsafe {
                VirtualAlloc(std::ptr::null(), SIZE, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE)
            } as usize;
            assert_ne!(at, 0);
            let page = Page(at);
            page.write(0x100, &returns(1));
            page.write(0x200, &returns(2));
            // sub rsp, 0x28; call 0x100; add rsp, 0x28; ret
            page.write(0x300, &[0x48, 0x83, 0xec, 0x28, 0xe8, 0xf7, 0xfd, 0xff, 0xff, 0x48, 0x83, 0xc4, 0x28, 0xc3]);
            page
        }

        fn write(&self, at: usize, bytes: &[u8]) {
            // SAFETY: inside our own page, which nothing else uses.
            unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), (self.0 + at) as *mut u8, bytes.len()) };
        }

        fn bytes(&self) -> Vec<u8> {
            // SAFETY: our own committed page.
            unsafe { std::slice::from_raw_parts(self.0 as *const u8, SIZE) }.to_vec()
        }

        fn call(&self, at: usize) -> u32 {
            // SAFETY: a function written above, of this signature.
            unsafe { std::mem::transmute::<usize, extern "C" fn() -> u32>(self.0 + at)() }
        }
    }

    impl Drop for Page {
        fn drop(&mut self) {
            // SAFETY: the allocation of `new`, no longer used.
            unsafe { VirtualFree(self.0 as *mut _, 0, MEM_RELEASE) };
        }
    }

    const CALL: [u8; 5] = [0xe8, 0xf7, 0xfd, 0xff, 0xff];

    fn hook() -> usize {
        hooked as *const () as usize
    }

    #[test]
    fn the_whole_set_goes_in_and_comes_out() {
        static FIRST: AtomicUsize = AtomicUsize::new(0);
        let page = Page::new();
        let before = page.bytes();
        let mut set = HookSet::new();
        set.expect("second", 0x200, &returns(2));
        set.detour("first", 0x100, &returns(1)[..5], &[], hook(), &FIRST);
        set.call_site("call", 0x304, &CALL, hook());
        set.patch("second", 0x200, &returns(2), &returns(7));
        // SAFETY: our own page, run by this thread only.
        let mut placed = unsafe { set.place(page.0, SIZE) }.expect("placed");
        assert_eq!((page.call(0x100), page.call(0x200), page.call(0x300)), (99, 7, 99));
        // SAFETY: the detour's copy of the function, of the same signature.
        let first = unsafe {
            std::mem::transmute::<usize, extern "C" fn() -> u32>(FIRST.load(Ordering::Acquire))()
        };
        assert_eq!(first, 1);
        // SAFETY: as above.
        assert_eq!(unsafe { placed.take_out() }, 0);
        assert!(page.bytes() == before, "the page is as it was");
        assert_eq!((page.call(0x100), page.call(0x200), page.call(0x300)), (1, 2, 1));
    }

    #[test]
    fn one_wrong_byte_writes_nothing() {
        static FIRST: AtomicUsize = AtomicUsize::new(0);
        let page = Page::new();
        page.write(0x207, &[0x90]);
        let before = page.bytes();
        let mut set = HookSet::new();
        set.detour("first", 0x100, &returns(1)[..5], &[], hook(), &FIRST);
        set.expect("second", 0x200, &returns(2));
        // SAFETY: our own page, run by this thread only.
        let refused = unsafe { set.place(page.0, SIZE) }.err();
        assert!(matches!(refused, Some(HookSetError::Unexpected { what: "second", at: 0x200 })), "{refused:?}");
        assert!(page.bytes() == before, "nothing was written");
        assert_eq!(FIRST.load(Ordering::Acquire), 0);
    }

    #[test]
    fn a_hook_that_fails_takes_the_others_out() {
        static FIRST: AtomicUsize = AtomicUsize::new(0);
        static SHORT: AtomicUsize = AtomicUsize::new(0);
        let page = Page::new();
        let before = page.bytes();
        let mut set = HookSet::new();
        set.detour("first", 0x100, &returns(1)[..5], &[], hook(), &FIRST);
        // Four bytes are too few for a jump: the bytes match, the detour is refused.
        set.detour("short", 0x200, &returns(2)[..4], &[], hook(), &SHORT);
        // SAFETY: our own page, run by this thread only.
        let refused = unsafe { set.place(page.0, SIZE) }.err();
        assert!(matches!(refused, Some(HookSetError::NotPlaced { what: "short", .. })), "{refused:?}");
        assert!(page.bytes() == before, "the first hook is out again");
        assert_eq!(page.call(0x100), 1);
    }

    #[test]
    fn overlapping_hooks_and_ranges_outside_are_refused() {
        static A: AtomicUsize = AtomicUsize::new(0);
        let page = Page::new();
        let mut set = HookSet::new();
        set.patch("wide", 0x100, &returns(1), &returns(3));
        set.detour("inside", 0x100, &returns(1)[..5], &[], hook(), &A);
        // SAFETY: our own page.
        let refused = unsafe { set.check(page.0, SIZE) };
        assert!(matches!(refused, Err(HookSetError::Overlap { .. })), "{refused:?}");
        let mut set = HookSet::new();
        set.within("data", SIZE - 2, 4);
        // SAFETY: as above.
        assert!(matches!(unsafe { set.check(page.0, SIZE) }, Err(HookSetError::Outside { .. })));
        let mut set = HookSet::new();
        set.expect("one", 0x100, &[1, 2]);
        set.expect("same", 0x101, &[2]);
        assert!(set.conflicts().is_empty());
        set.expect("other", 0x101, &[3]);
        assert_eq!(set.conflicts(), ["one and other at 0x101"]);
        let mut set = HookSet::new();
        set.expect("past the end", SIZE - 2, &[0; 4]);
        // SAFETY: as above.
        let refused = unsafe { set.check(page.0, SIZE) };
        assert!(matches!(refused, Err(HookSetError::Outside { .. })), "{refused:?}");
    }
}
