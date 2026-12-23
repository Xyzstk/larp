//! Skipping the title's Bink movies (`LARP_SKIP_BINK`). The title's own
//! Bink DLL stays loaded and opens every movie as before, but a movie that is
//! skipped is put on its last frame before its first one is shown and no
//! frame of it is decoded, so the title's own end-of-movie check ends it at
//! once. Off unless asked for: `1` skips the movies that do not loop (logos,
//! intros), `all` those that loop too (menu backgrounds, which then stay
//! dark). `LARP_SKIP_INTRO=1` skips only the intro, straight to the menu:
//! the title opens its movies from memory, so no name reaches the DLL, and
//! the intro is the first movie, skipped only when its size and length are
//! the intro's ([`INTRO`]); no later movie is skipped.
//!
//! Only the exports a player loop calls on an open movie are wrapped; they
//! all take the movie first and at most three integer or pointer arguments,
//! so a wrapper passes all four argument registers on unchanged. Opening,
//! frame buffers, sound and the decoding threads go straight to the DLL.
//! Each movie is classified once, on the first of these calls, when its
//! looping flag is final (`BinkSetWillLoop` may change it after opening). Cached
//! hits only read the decision; terminal frame fields are initialized on insert.
//!
//! Imports bound by the loader are wrapped ([`SkipMovies`]): those of the
//! executable and its DLLs at startup (beneath the FidelityFX interposer,
//! which only looks at its own DLL), and those of DLLs the title loads
//! later; a Bink export looked up with `GetProcAddress` is not.
//!
//! Written by C-GDev (fork PR 613, 75fe122c; the idea from XCL PR #1053,
//! code written anew for VIctory's loader), as carried in
//! CuteBooty/victory-8gb and lobomfz/VIctory-xmem (0a4aadf, 25b1a09);
//! the `VICTORY_` switches renamed `LARP_` for this tree.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

use larp_loader::{ImportResolver, Provenance, Resolution};
use larp_pe::ImportSymbol;

/// Which movies are skipped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum Mode {
    Off,
    /// Movies that play once.
    NotLooping,
    All,
    /// Only the intro.
    Intro,
}

/// The intro's width, height and frame count; the title's other movies are
/// 1920x1080.
const INTRO: (u32, u32, u32) = (3840, 2160, 450);
/// Whether the first movie has been looked at ([`Mode::Intro`]).
static FIRST_SEEN: AtomicBool = AtomicBool::new(false);

/// `LARP_SKIP_BINK` (`0`, `1` or `all`), as [`larp_core::switch::word`]
/// reads it.
fn parse_mode(value: Option<&OsStr>) -> Mode {
    match larp_core::switch::word_in("LARP_SKIP_BINK", value, &["0", "1", "all"]) {
        Some("1") => Mode::NotLooping,
        Some("all") => Mode::All,
        _ => Mode::Off,
    }
}

/// The start of the player's movie structure (`HBINK` points at it).
#[repr(C)]
#[allow(dead_code)] // the layout; not every field is read
struct Movie {
    width: u32,
    height: u32,
    frames: u32,
    /// The frame shown now, from 1.
    frame_num: u32,
    last_frame_num: u32,
    frame_rate: u32,
    frame_rate_div: u32,
    read_error: u32,
    open_flags: u32,
}
const _: () = {
    assert!(std::mem::size_of::<Movie>() == 0x24);
    assert!(std::mem::offset_of!(Movie, width) == 0x00);
    assert!(std::mem::offset_of!(Movie, height) == 0x04);
    assert!(std::mem::offset_of!(Movie, frames) == 0x08);
    assert!(std::mem::offset_of!(Movie, frame_num) == 0x0c);
    assert!(std::mem::offset_of!(Movie, last_frame_num) == 0x10);
    assert!(std::mem::offset_of!(Movie, frame_rate) == 0x14);
    assert!(std::mem::offset_of!(Movie, frame_rate_div) == 0x18);
    assert!(std::mem::offset_of!(Movie, read_error) == 0x1c);
    assert!(std::mem::offset_of!(Movie, open_flags) == 0x20);
};

/// `open_flags`: the movie starts over after its last frame.
const WILL_LOOP: u32 = 0x80;

/// The wrapped exports, in the order of [`WRAPPERS`].
const NAMES: [&str; 9] = [
    "BinkClose",
    "BinkWait",
    "BinkShouldSkip",
    "BinkDoFrame",
    "BinkDoFrameAsync",
    "BinkDoFrameAsyncMulti",
    "BinkDoFrameAsyncWait",
    "BinkNextFrame",
    "BinkGoto",
];
const CLOSE: usize = 0;

type Export = extern "system" fn(*mut Movie, usize, usize, usize) -> usize;

const WRAPPERS: [Export; 9] = [
    close,
    wait,
    should_skip,
    do_frame,
    do_frame_async,
    do_frame_async_multi,
    do_frame_async_wait,
    next_frame,
    goto,
];

/// The DLL's own address of each wrapped export (0 until bound).
static ORIGINALS: [AtomicUsize; 9] = [const { AtomicUsize::new(0) }; 9];
/// The [`Mode`] the wrappers were bound with.
static MODE: AtomicU8 = AtomicU8::new(Mode::Off as u8);
#[derive(Clone, Copy)]
enum Seen {
    Played,
    Skipped,
    SkippedLooping { frame: Duration, due: Option<Instant> },
}

/// Read-mostly cache; only skipped looping waits update an existing entry.
static MOVIES: RwLock<Option<HashMap<usize, Seen>>> = RwLock::new(None);

/// The address an import of `dll!name` found at `address` is bound to:
/// a wrapper when movies are skipped and it is a wrapped Bink export.
pub fn wrap(dll: &str, name: &str, address: usize) -> usize {
    static FROM_ENV: OnceLock<Mode> = OnceLock::new();
    let mode = *FROM_ENV.get_or_init(|| {
        let mut mode = parse_mode(std::env::var_os("LARP_SKIP_BINK").as_deref());
        if mode == Mode::Off && larp_core::switch::on("LARP_SKIP_INTRO") {
            mode = Mode::Intro;
        }
        if mode != Mode::Off {
            tracing::info!(?mode, "Bink movies are skipped");
        }
        mode
    });
    wrap_with(mode, dll, name, address)
}

fn wrap_with(mode: Mode, dll: &str, name: &str, address: usize) -> usize {
    let is_bink = dll
        .get(..4)
        .is_some_and(|start| start.eq_ignore_ascii_case("bink"));
    if mode == Mode::Off || !is_bink || address == 0 {
        return address;
    }
    let Some(i) = NAMES.iter().position(|&n| n == name) else {
        return address;
    };
    // One Bink DLL: the wrappers call the first one's exports.
    let first = ORIGINALS[i].compare_exchange(0, address, Ordering::AcqRel, Ordering::Acquire);
    if first.is_err_and(|bound| bound != address) {
        tracing::warn!(dll, name, "a second Bink DLL: its movies are not skipped");
        return address;
    }
    MODE.store(mode as u8, Ordering::Relaxed);
    WRAPPERS[i] as usize
}

/// Calls the DLL's own export `i`.
fn forward(i: usize, movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    let address = ORIGINALS[i].load(Ordering::Acquire);
    // SAFETY: only a wrapper calls this, and a wrapper is only bound once
    // its original is stored; every wrapped export has this shape (see the
    // module comment).
    let original: Export = unsafe { std::mem::transmute::<usize, Export>(address) };
    original(movie, a, b, c)
}

fn movies_read() -> std::sync::RwLockReadGuard<'static, Option<HashMap<usize, Seen>>> {
    MOVIES.read().unwrap_or_else(|e| e.into_inner())
}

fn movies_write() -> std::sync::RwLockWriteGuard<'static, Option<HashMap<usize, Seen>>> {
    MOVIES.write().unwrap_or_else(|e| e.into_inner())
}

/// Whether `movie` is skipped, deciding it the first time. A skipped movie
/// has its terminal frame fields initialized once; cached hits are read-only.
fn skipped(movie: *mut Movie) -> bool {
    !matches!(seen(movie), Seen::Played)
}

fn seen(movie: *mut Movie) -> Seen {
    if movie.is_null() {
        return Seen::Played;
    }
    let key = movie as usize;
    if let Some(skip) = movies_read()
        .as_ref()
        .and_then(|movies| movies.get(&key))
        .copied()
    {
        return skip;
    }

    let (decision, width, height, frames, looping) = {
        let mut guard = movies_write();
        let movies = guard.get_or_insert_with(HashMap::new);
        if let Some(&skip) = movies.get(&key) {
            return skip;
        }

        let (width, height, frames, open_flags) = {
            // SAFETY: the title passes the live handle opened by Bink; the
            // pointer addresses the movie structure, which starts with `Movie`.
            let movie = unsafe { &*movie };
            (movie.width, movie.height, movie.frames, movie.open_flags)
        };
        let looping = open_flags & WILL_LOOP != 0;
        let mode = MODE.load(Ordering::Relaxed);
        let wanted = if mode == Mode::Intro as u8 {
            let first = !FIRST_SEEN.swap(true, Ordering::Relaxed);
            first && (width, height, frames) == INTRO
        } else {
            !looping || mode == Mode::All as u8
        };
        let skip = frames > 0 && wanted;
        let decision = if skip {
            // SAFETY: Bink supplied a live handle. The MOVIES write lock
            // serializes this first classification; skipped frame exports
            // return before calling the DLL, and the title reads these fields.
            let movie = unsafe { &mut *movie };
            movie.frame_num = frames;
            movie.last_frame_num = frames;
            if looping {
                Seen::SkippedLooping { frame: frame_time(movie.frame_rate, movie.frame_rate_div), due: None }
            } else {
                Seen::Skipped
            }
        } else {
            Seen::Played
        };
        movies.insert(key, decision);
        (decision, width, height, frames, looping)
    };
    let skip = !matches!(decision, Seen::Played);
    tracing::info!(width, height, frames, looping, skip, "Bink movie");
    decision
}

fn frame_time(rate: u32, div: u32) -> Duration {
    if rate == 0 || div == 0 {
        return Duration::from_secs(1) / 30;
    }
    (Duration::from_secs(u64::from(div)) / rate)
        .clamp(Duration::from_nanos(1), Duration::from_secs(1))
}

fn skipped_wait(movie: *mut Movie, now: impl FnOnce() -> Instant) -> Option<usize> {
    match seen(movie) {
        Seen::Played => None,
        Seen::Skipped => Some(0),
        Seen::SkippedLooping { due, .. } => {
            let now = now();
            if due.is_some_and(|due| now < due) {
                return Some(1);
            }
            // Another waiter may advance the deadline, or close may remove
            // this entry. Recheck under the write lock without touching the
            // movie's fields or classifying the address again.
            let mut movies = movies_write();
            let Some(entry) = movies.as_mut().and_then(|movies| movies.get_mut(&(movie as usize))) else {
                return Some(1);
            };
            match entry {
                Seen::Played => None,
                Seen::Skipped => Some(0),
                Seen::SkippedLooping { frame, due } => {
                    if due.is_some_and(|due| now < due) {
                        Some(1)
                    } else {
                        *due = Some(now + *frame);
                        Some(0)
                    }
                }
            }
        }
    }
}

extern "system" fn wait(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    skipped_wait(movie, Instant::now).unwrap_or_else(|| forward(1, movie, a, b, c))
}

extern "system" fn close(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
    {
        let mut guard = movies_write();
        if let Some(movies) = guard.as_mut() {
            movies.remove(&(movie as usize));
        }
    }
    forward(CLOSE, movie, a, b, c)
}

/// Generates the wrapper of export `$i` (in [`NAMES`]): it answers
/// `$skipped` for a skipped movie and calls the DLL for any other.
macro_rules! wrapper {
    ($name:ident, $i:literal, $skipped:expr) => {
        extern "system" fn $name(movie: *mut Movie, a: usize, b: usize, c: usize) -> usize {
            if skipped(movie) {
                return $skipped;
            }
            forward($i, movie, a, b, c)
        }
    };
}

// Nothing to skip; decoding done at once
// (a started asynchronous decode is reported started and finished); no
// advancing or seeking off the last frame.
wrapper!(should_skip, 2, 0);
wrapper!(do_frame, 3, 0);
wrapper!(do_frame_async, 4, 1);
wrapper!(do_frame_async_multi, 5, 1);
wrapper!(do_frame_async_wait, 6, 1);
wrapper!(next_frame, 7, 0);
wrapper!(goto, 8, 0);

/// Resolves through `inner`, binding the title's Bink exports to the
/// wrappers above when `LARP_SKIP_BINK` asks for it.
pub struct SkipMovies<'a> {
    pub inner: &'a dyn ImportResolver,
}

impl ImportResolver for SkipMovies<'_> {
    fn resolve(&self, dll: &str, symbol: &ImportSymbol) -> Resolution {
        match (self.inner.resolve(dll, symbol), symbol) {
            (
                Resolution::Found {
                    address,
                    provenance: Provenance::Title,
                },
                ImportSymbol::Name { name, .. },
            ) => Resolution::Found {
                address: wrap(dll, name, address),
                provenance: Provenance::Title,
            },
            (found, _) => found,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_values() {
        let mode = |v: &str| parse_mode(Some(OsStr::new(v)));
        assert_eq!(parse_mode(None), Mode::Off);
        assert_eq!(mode(""), Mode::Off);
        assert_eq!(mode("0"), Mode::Off);
        assert_eq!(mode("1"), Mode::NotLooping);
        assert_eq!(mode("all"), Mode::All);
        assert_eq!(mode(" ALL "), Mode::All);
        assert_eq!(mode("yes"), Mode::Off);
    }

    #[test]
    fn loop_pacing_uses_the_movie_rate_and_bounds_extremes() {
        assert_eq!(frame_time(30, 1), Duration::from_secs(1) / 30);
        assert_eq!(frame_time(30_000, 1001), Duration::from_secs(1001) / 30_000);
        assert_eq!(frame_time(0, 1), Duration::from_secs(1) / 30);
        assert_eq!(frame_time(30, 0), Duration::from_secs(1) / 30);
        assert_eq!(frame_time(1, 10), Duration::from_secs(1));
        assert_eq!(frame_time(u32::MAX, 1), Duration::from_nanos(1));
    }

    static CALLS: AtomicUsize = AtomicUsize::new(0);
    static CLOSED: AtomicUsize = AtomicUsize::new(0);

    extern "system" fn dll_wait(_: *mut Movie, _: usize, _: usize, _: usize) -> usize {
        CALLS.fetch_add(1, Ordering::Relaxed);
        7
    }
    extern "system" fn dll_next(movie: *mut Movie, _: usize, _: usize, _: usize) -> usize {
        CALLS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the test's own movie.
        unsafe { (*movie).frame_num += 1 };
        0
    }
    extern "system" fn dll_close(_: *mut Movie, _: usize, _: usize, _: usize) -> usize {
        CLOSED.fetch_add(1, Ordering::Relaxed);
        0
    }

    fn movie(frames: u32, open_flags: u32) -> Box<Movie> {
        Box::new(Movie {
            width: 1920,
            height: 1080,
            frames,
            frame_num: 1,
            last_frame_num: 0,
            frame_rate: 30,
            frame_rate_div: 1,
            read_error: 0,
            open_flags,
        })
    }

    fn movies_empty() -> bool {
        MOVIES
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .map_or(true, HashMap::is_empty)
    }

    // The wrappers' state is global, so all of it in one test.
    #[test]
    fn skips_movies_and_passes_the_rest_through() {
        let bind = |mode, dll: &str, name: &str, f: Export| -> Export {
            let address = wrap_with(mode, dll, name, f as usize);
            // SAFETY: either `f` or a wrapper of the same type.
            unsafe { std::mem::transmute::<usize, Export>(address) }
        };
        let dll = "Bink2Scarlett.dll";
        // Off, other DLLs and exports that are not wrapped stay as they are.
        assert_eq!(wrap_with(Mode::Off, dll, "BinkWait", 0x1000), 0x1000);
        assert_eq!(wrap_with(Mode::All, "game.dll", "BinkWait", 0x1000), 0x1000);
        assert_eq!(wrap_with(Mode::All, dll, "BinkGetRects", 0x1000), 0x1000);

        let wait = bind(Mode::NotLooping, dll, "BinkWait", dll_wait);
        let next = bind(Mode::NotLooping, dll, "BinkNextFrame", dll_next);
        let close = bind(Mode::NotLooping, dll, "BinkClose", dll_close);
        let do_async = bind(Mode::NotLooping, dll, "BinkDoFrameAsyncMulti", dll_wait);
        assert_ne!(wait as usize, dll_wait as *const () as usize);
        // A second Bink DLL keeps its own exports.
        assert_eq!(
            wrap_with(Mode::NotLooping, "bink2other.dll", "BinkWait", 0x2000),
            0x2000
        );

        // A movie that plays once is on its last frame at its first wait,
        // and stays there; the DLL is not called until it is closed.
        let mut intro = movie(300, 0);
        let intro_ptr: *mut Movie = &mut *intro;
        assert_eq!(wait(intro_ptr, 0, 0, 0), 0);
        assert_eq!((intro.frame_num, intro.last_frame_num), (300, 300));

        // Cached async callbacks on one movie are read-only and can share the
        // map read lock instead of serializing on a process-wide mutex.
        let intro_addr = intro_ptr as usize;
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(move || {
                    for _ in 0..128 {
                        assert_eq!(do_async(intro_addr as *mut Movie, 0, 0, 0), 1);
                    }
                });
            }
        });

        // Concurrent first callbacks still publish one decision and initialize
        // the terminal frame fields exactly once under the map write lock.
        let mut parallel = movie(300, 0);
        let parallel_ptr: *mut Movie = &mut *parallel;
        let parallel_addr = parallel_ptr as usize;
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(move || {
                    for _ in 0..128 {
                        assert_eq!(do_async(parallel_addr as *mut Movie, 0, 0, 0), 1);
                    }
                });
            }
        });
        assert_eq!((parallel.frame_num, parallel.last_frame_num), (300, 300));
        assert_eq!(do_async(intro_ptr, 0, 0, 0), 1);
        assert_eq!(next(intro_ptr, 0, 0, 0), 0);
        assert_eq!(intro.frame_num, 300);
        assert_eq!(CALLS.load(Ordering::Relaxed), 0);

        // A looping one plays.
        let mut menu = movie(120, WILL_LOOP);
        let menu_ptr: *mut Movie = &mut *menu;
        assert_eq!(wait(menu_ptr, 0, 0, 0), 7);
        next(menu_ptr, 0, 0, 0);
        assert_eq!(menu.frame_num, 2);
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);

        close(intro_ptr, 0, 0, 0);
        close(menu_ptr, 0, 0, 0);
        close(parallel_ptr, 0, 0, 0);
        assert_eq!(CLOSED.load(Ordering::Relaxed), 3);
        assert!(movies_empty());

        // With `all`, looping movies are skipped too (decided per movie,
        // when it is first seen).
        bind(Mode::All, dll, "BinkWait", dll_wait);
        let mut menu = movie(120, WILL_LOOP);
        let menu_ptr: *mut Movie = &mut *menu;
        let start = Instant::now();
        let frame = frame_time(30, 1);
        assert_eq!(skipped_wait(menu_ptr, || start), Some(0));
        assert_eq!(skipped_wait(menu_ptr, || start), Some(1));
        assert_eq!(skipped_wait(menu_ptr, || start + frame / 2), Some(1));
        // Another waiter can publish the deadline between the cached read
        // and the write lock; the outer waiter must recheck it.
        assert_eq!(skipped_wait(menu_ptr, || {
            assert_eq!(skipped_wait(menu_ptr, || start + frame), Some(0));
            start + frame
        }), Some(1));
        assert_eq!(skipped_wait(menu_ptr, || start + frame * 10), Some(0));
        assert_eq!(skipped_wait(menu_ptr, || start + frame * 10), Some(1));
        assert_eq!(menu.frame_num, 120);
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);
        close(menu_ptr, 0, 0, 0);
        assert!(movies_empty());
        // Reopening, even at the same address, has no old deadline.
        assert_eq!(skipped_wait(menu_ptr, || start), Some(0));
        close(menu_ptr, 0, 0, 0);
        // A null handle (a failed open) goes to the DLL.
        assert_eq!(wait(std::ptr::null_mut(), 0, 0, 0), 7);

        // The intro only: the first movie, when it is the 4K one of 450
        // frames; not another movie, nor a later one like the intro.
        bind(Mode::Intro, dll, "BinkWait", dll_wait);
        let intro = || {
            let mut m = movie(450, 0);
            (m.width, m.height) = (3840, 2160);
            m
        };
        let mut first = intro();
        let first_ptr: *mut Movie = &mut *first;
        let mut again = intro();
        let again_ptr: *mut Movie = &mut *again;
        let mut logo = movie(450, 0);
        let logo_ptr: *mut Movie = &mut *logo;
        assert_eq!(wait(first_ptr, 0, 0, 0), 0);
        assert_eq!(first.frame_num, 450);
        assert_eq!(wait(again_ptr, 0, 0, 0), 7);
        assert_eq!(wait(logo_ptr, 0, 0, 0), 7);
        for m in [first_ptr, again_ptr, logo_ptr] {
            close(m, 0, 0, 0);
        }
        // A first movie that is not the intro: nothing is skipped.
        FIRST_SEEN.store(false, Ordering::Relaxed);
        let mut logo = movie(450, 0);
        let logo_ptr: *mut Movie = &mut *logo;
        let mut late = intro();
        let late_ptr: *mut Movie = &mut *late;
        assert_eq!(wait(logo_ptr, 0, 0, 0), 7);
        assert_eq!(wait(late_ptr, 0, 0, 0), 7);
        close(logo_ptr, 0, 0, 0);
        close(late_ptr, 0, 0, 0);
    }
}

#[cfg(test)]
#[path = "bink_lock_bench.rs"]
mod lock_bench;
