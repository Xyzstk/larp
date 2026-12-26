//! The title's two pools whose free places are the bits of a word: 40 events
//! that batches of its jobs wait on, and 16 locks, one for each of its shared
//! tables. What takes from them has two faults:
//!
//! - It clears the bit of the place it took with a mask rotated in 32 bits and
//!   widened with its sign. For place 31 that mask is 0x7FFF_FFFF, and places
//!   32 to 39 go with it, for the rest of the run.
//! - It does not look whether a place is free. With none, the lowest set bit
//!   of 0 is place 64: past the end, in the memory of the next pool. A wait on
//!   that is a wait on no event, and giving it back frees place 0, which
//!   somebody else holds.
//!
//! Both functions of both pools are replaced ([`Pool`]). A place is taken by
//! its own bit, and with none free there is one of ours, made as it is needed
//! and kept for the next time. Waiting for a place to come back is no way: an
//! event is held by a batch that may be waiting for a job which begins a batch
//! of its own, and a lock for as long as its table lives.
//!
//! A new lock of ours is a copy of the title's first one as that is handed out
//! for the first time, so nothing here says how the title lays a lock out.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, Once, OnceLock};

use larp_game::hooks::{BitPool, BitPools};
use windows_sys::Win32::System::Threading::CreateEventW;

const SWITCH: &str = "LARP_WAIT_EVENTS";

/// One of ours: as large and as aligned as the larger of the title's.
#[repr(C, align(32))]
struct Own([AtomicU64; 4]);

/// What a new one of ours holds.
#[derive(Clone, Copy)]
enum Fresh {
    /// An event of its own, its handle in the first word: one that a wait
    /// takes back down, as the title's.
    Event,
    /// The words of the title's lock at its first hand-out.
    Lock,
}

struct Pool {
    what: &'static str,
    /// Addresses of the title's word of free places and of its first place.
    mask: usize,
    first: usize,
    stride: usize,
    count: usize,
    fresh: Fresh,
    /// [`Fresh::Lock`]'s words.
    lock: OnceLock<[u64; 4]>,
    /// Addresses of ours: every one made, never let go, and those free.
    own: Mutex<(Vec<usize>, Vec<usize>)>,
}

impl Pool {
    /// # Safety
    /// `mask` is the address of an aligned u64 that stays mapped and that only
    /// this pool and what sets it up touch, `first` that of `count` places
    /// `stride` bytes apart.
    unsafe fn new(what: &'static str, base: usize, p: &BitPool, fresh: Fresh) -> Self {
        Self {
            what,
            mask: base + p.mask,
            first: base + p.first,
            stride: p.stride,
            count: p.count,
            fresh,
            lock: OnceLock::new(),
            own: Mutex::default(),
        }
    }

    fn mask(&self) -> &AtomicU64 {
        // SAFETY: by `new`'s contract.
        unsafe { &*(self.mask as *const AtomicU64) }
    }

    fn own(&self) -> MutexGuard<'_, (Vec<usize>, Vec<usize>)> {
        self.own.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The address of a place nobody else has.
    fn take(&self) -> usize {
        let places = u64::MAX >> (64 - self.count);
        // Acquire: what the giver of the place wrote is seen by its taker.
        let taken = self.mask().fetch_update(Ordering::Acquire, Ordering::Relaxed, |free| {
            let free_here = free & places;
            (free_here != 0).then(|| free ^ (free_here & free_here.wrapping_neg()))
        });
        let at = match taken {
            Ok(free) => self.first + (free & places).trailing_zeros() as usize * self.stride,
            Err(_) => return self.take_own(),
        };
        if matches!(self.fresh, Fresh::Lock) {
            // SAFETY: a place of the title's, ours alone since its bit is.
            self.lock.get_or_init(|| unsafe { (at as *const [u64; 4]).read() });
        }
        at
    }

    fn take_own(&self) -> usize {
        loop {
            if let Some(at) = self.own().1.pop() {
                return at;
            }
            if let Some(words) = self.words() {
                let at = std::ptr::from_ref(Box::leak(Box::new(Own(words.map(AtomicU64::new))))) as usize;
                let mut own = self.own();
                own.0.push(at);
                let made = own.0.len();
                drop(own);
                if made.is_power_of_two() {
                    tracing::info!(
                        "{}: all {} of the title's are taken, {made} more made so far ({SWITCH})",
                        self.what,
                        self.count
                    );
                }
                return at;
            }
            // The system makes no event: only a place given back helps.
            std::thread::sleep(std::time::Duration::from_millis(1));
            // Acquire: as in `take`.
            if self.mask().load(Ordering::Acquire) & (u64::MAX >> (64 - self.count)) != 0 {
                return self.take();
            }
        }
    }

    fn words(&self) -> Option<[u64; 4]> {
        match self.fresh {
            Fresh::Event => {
                // SAFETY: an unnamed event with the default security.
                let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
                (!event.is_null()).then_some([event as u64, 0, 0, 0])
            }
            Fresh::Lock => self.lock.get().copied(),
        }
    }

    /// The place at `at` is free again.
    fn give(&self, at: usize) {
        let offset = at.wrapping_sub(self.first);
        if offset < self.count * self.stride {
            // Release: with `take`.
            self.mask().fetch_or(1 << (offset / self.stride), Ordering::Release);
            return;
        }
        let mut own = self.own();
        if own.0.contains(&at) && !own.1.contains(&at) {
            own.1.push(at);
            return;
        }
        drop(own);
        static SAID: Once = Once::new();
        SAID.call_once(|| tracing::warn!("{}: {at:#x} is given back and is none of them (said once)", self.what));
    }
}

static EVENTS: OnceLock<Pool> = OnceLock::new();
static LOCKS: OnceLock<Pool> = OnceLock::new();

const PLACED: &str = "set before the replacements are placed";

extern "system" fn take_event() -> usize {
    EVENTS.get().expect(PLACED).take()
}
extern "system" fn give_event(at: usize) {
    EVENTS.get().expect(PLACED).give(at)
}
extern "system" fn take_lock() -> usize {
    LOCKS.get().expect(PLACED).take()
}
extern "system" fn give_lock(at: usize) {
    LOCKS.get().expect(PLACED).give(at)
}

/// Replaces the four functions in the image at `base`; none where one of them
/// is other code.
///
/// # Safety
/// The image is mapped at `base`, stays so, and no title thread runs yet.
pub(crate) unsafe fn install(hash: &str, base: usize) {
    const WITHOUT: &str = "with more than its events in use the title may hang or jump to nowhere";
    if larp_core::switch::asked(SWITCH) == Some(false) {
        tracing::info!("wait events: the title's own functions stay ({SWITCH})");
        return;
    }
    let Some(BitPools { events, locks }) = larp_game::hooks::hooks(hash).and_then(|h| h.bit_pools) else {
        tracing::debug!("wait events: none known of this build: {WITHOUT}");
        return;
    };
    // The givers first: they serve the title's own takers too, should one of
    // the takers not be replaced.
    let functions = [
        (events.give, give_event as *const () as usize),
        (events.take, take_event as *const () as usize),
        (locks.give, give_lock as *const () as usize),
        (locks.take, take_lock as *const () as usize),
    ];
    for ((rva, code), _) in functions {
        // SAFETY: by contract, the function's code in the image.
        if unsafe { std::slice::from_raw_parts((base + rva) as *const u8, code.len()) } != code {
            tracing::warn!("wait events: the code at title+{rva:#x} is not the code the table names: {WITHOUT}");
            return;
        }
    }
    // SAFETY: the pools of this image, whose words only the four functions and
    // the title's set-up touch.
    let _ = unsafe { EVENTS.set(Pool::new("wait events", base, &events, Fresh::Event)) };
    // SAFETY: as above.
    let _ = unsafe { LOCKS.set(Pool::new("table locks", base, &locks, Fresh::Lock)) };
    for ((rva, code), hook) in functions {
        // SAFETY: compared above, whole functions of the hooks' signatures; the
        // first instruction of each is seven bytes.
        if let Err(e) = unsafe { larp_loader::replace(base + rva, &code[..7], hook) } {
            tracing::warn!("wait events: title+{rva:#x} not replaced: {e}: {WITHOUT}");
            return;
        }
    }
    tracing::debug!("hook: the title's wait events and table locks do not run out");
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows_sys::Win32::System::Threading::{SetEvent, WaitForSingleObject};

    fn table() -> BitPools {
        larp_game::hooks::hooks(larp_game::KNOWN_BUILDS[0].blake3).unwrap().bit_pools.unwrap()
    }

    /// A pool of the title's layout in memory of the test's own: the word at
    /// 0, the places from 64 on, all free.
    fn pool(count: usize, stride: usize, fresh: Fresh) -> (Pool, usize) {
        let own = |i: usize| Own(std::array::from_fn(|w| AtomicU64::new((i * 4 + w) as u64)));
        let memory: &'static [Own] = Vec::leak((0..64).map(own).collect());
        let base = memory.as_ptr() as usize;
        memory[0].0[0].store(u64::MAX >> (64 - count), Ordering::Relaxed);
        let p = BitPool { take: (0, &[]), give: (0, &[]), mask: 0, first: 64, stride, count };
        // SAFETY: the memory above.
        (unsafe { Pool::new("test", base, &p, fresh) }, base + 64)
    }

    /// The mask the title makes for a place, and what it leaves of the word.
    fn titles_own(free: u64) -> u64 {
        let place = free.trailing_zeros();
        free & (-2i32).rotate_left(place % 32) as i64 as u64
    }

    #[test]
    fn the_place_31_does_not_take_the_eight_behind_it() {
        // The title's arithmetic, for contrast.
        assert_eq!(titles_own(0xFF_8000_0000), 0);
        let (pool, first) = pool(40, 8, Fresh::Event);
        for place in 0..40 {
            assert_eq!(pool.take(), first + place * 8);
        }
        assert_eq!(pool.mask().load(Ordering::Relaxed), 0);
        pool.give(first + 35 * 8);
        pool.give(first + 31 * 8);
        assert_eq!(pool.mask().load(Ordering::Relaxed), 1 << 35 | 1 << 31);
        assert_eq!((pool.take(), pool.take()), (first + 31 * 8, first + 35 * 8));
    }

    /// With all taken there are events of ours, each its own, which work as
    /// one, and giving them back frees none of the title's.
    #[test]
    fn past_the_last_event_there_are_more() {
        let (pool, first) = pool(40, 8, Fresh::Event);
        let title: HashSet<usize> = (0..40).map(|_| pool.take()).collect();
        let more = [pool.take(), pool.take()];
        assert!(more[0] != more[1] && more.iter().all(|at| !title.contains(at)));
        for at in more {
            // SAFETY: one of ours: the handle in its first word.
            unsafe {
                let event = (at as *const usize).read() as _;
                assert_eq!(WaitForSingleObject(event, 0), WAIT_TIMEOUT);
                assert_ne!(SetEvent(event), 0);
                assert_eq!(WaitForSingleObject(event, 0), WAIT_OBJECT_0);
                assert_eq!(WaitForSingleObject(event, 0), WAIT_TIMEOUT, "down again by the wait");
            }
        }
        pool.give(more[0]);
        pool.give(more[0]);
        assert_eq!(pool.mask().load(Ordering::Relaxed), 0, "nobody's place 0");
        assert_eq!(pool.take(), more[0]);
        assert_ne!(pool.take(), more[0], "given back twice, had once");
        // What the title's own taker gives at an empty word.
        pool.give(first + 64 * 8);
        assert_eq!(pool.mask().load(Ordering::Relaxed), 0);
        assert_ne!(pool.take(), first + 64 * 8, "none of them, so not handed out");
    }

    #[test]
    fn a_lock_of_ours_starts_as_the_titles_first_did() {
        let (pool, first) = pool(16, 32, Fresh::Lock);
        // SAFETY: a place of the test's pool or one of ours.
        let words = |at: usize| unsafe { (at as *const [u64; 4]).read() };
        let fresh = words(first);
        // Bits that are no place are none to take.
        pool.mask().store(u64::MAX, Ordering::Relaxed);
        assert_eq!(pool.take(), first);
        // SAFETY: as above; used by its holder from here on.
        unsafe { (first as *mut u64).write(77) };
        for place in 1..16 {
            assert_eq!(pool.take(), first + place * 32);
        }
        let ours = pool.take();
        assert_eq!(ours % 32, 0);
        assert_eq!(words(ours), fresh);
        assert_eq!(pool.mask().load(Ordering::Relaxed), u64::MAX << 16);
    }

    #[test]
    fn no_two_threads_hold_the_same_place() {
        let (pool, _) = pool(3, 8, Fresh::Event);
        let held = Mutex::new(HashSet::new());
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..2000 {
                        let at = pool.take();
                        assert!(held.lock().unwrap().insert(at), "{at:#x} twice");
                        assert!(held.lock().unwrap().remove(&at));
                        pool.give(at);
                    }
                });
            }
        });
        assert_eq!(pool.mask().load(Ordering::Relaxed), 0b111);
        assert!(pool.own.lock().unwrap().0.len() <= 8, "no more than are held at once");
    }

    /// The offsets are those the functions' own operands name.
    #[test]
    fn the_table_is_what_the_titles_code_says() {
        let t = table();
        let names = |(rva, code): (usize, &[u8]), operand: usize, end: usize| {
            let d = i32::from_le_bytes(code[operand..operand + 4].try_into().unwrap());
            (rva + end).wrapping_add_signed(d as isize)
        };
        // mov rax, [mask]; lea rax, [first], less 0x140 for the locks.
        assert_eq!(names(t.events.take, 3, 7), t.events.mask);
        assert_eq!(names(t.events.take, 39, 43), t.events.first);
        assert_eq!(names(t.locks.take, 3, 7), t.locks.mask);
        assert_eq!(names(t.locks.take, 42, 46) + 0x140, t.locks.first);
        // lea rax, [first]; lock or [mask], rax.
        assert_eq!(names(t.events.give, 3, 7), t.events.first);
        assert_eq!(names(t.events.give, 26, 30), t.events.mask);
        assert_eq!(names(t.locks.give, 3, 7) + 0x140, t.locks.first);
        assert_eq!(names(t.locks.give, 32, 36), t.locks.mask);
        // The 40 events end where the 16 locks begin, those at the words.
        assert_eq!(t.events.first + t.events.count * t.events.stride, t.locks.first);
        assert_eq!(t.locks.first + t.locks.count * t.locks.stride, t.events.mask);
    }
}
