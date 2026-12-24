//! Which of the host's processors the title runs on.
//!
//! The console is uniform: eight cores of one kind with two hardware
//! threads each, seven of them the title's, which are the fourteen
//! processors its masks count. The title places its threads by those
//! numbers with `SetThreadGroupAffinity`, its only placement call (the five
//! recording threads share 8 to 12). On the console that only keeps groups
//! of threads apart; it says nothing about which of a host's cores are the
//! better ones, and a host has kinds: cores with a larger shared cache, or
//! cores of a faster class.
//!
//! `LARP_CORES` says what is done:
//! - `fast`, the default: the threads that run the title are bound to the
//!   host's better cores ([`better`]), with the layer's threads that do a
//!   frame's work beside them, and the title's masks are not passed on: the
//!   host's scheduler spreads those threads over those cores. Other threads
//!   normally keep the process mask, including writers, watchers, storage,
//!   XMA and the host libraries' threads. During native NVIDIA startup
//!   warmup, background pipeline workers temporarily use separate physical
//!   cores on the larger-L3 X3D cache domain first (spilling onto the
//!   smaller-L3 domain's physical cores only if the pool exceeds the larger
//!   domain) and restore their mask immediately after each warmup compile.
//!   The process itself is not bound: a thread's mask must lie inside its
//!   process's. A new thread starts with its process's mask, not its
//!   creator's (on Windows; Wine's server does the same), so
//!   each thread is bound by itself, before it runs anything of its own:
//!   - the title's main thread first thing (`spawn_main`'s start, [`title_thread`]);
//!   - every thread a title image creates: the title's `CreateThread` is
//!     this module's, which creates it suspended and binds it ([`CreateThread`]);
//!   - the layer's threads that run title code (the task queues' workers,
//!     delayed deliveries and completions, input callbacks, suspend
//!     routines) as each starts ([`title_thread`]);
//!   - the layer's frame threads as each starts (`larp_gpu::on_frame_thread`).
//!
//!   A mask a title image gives a thread with `SetThreadAffinityMask` (the
//!   video library's, for its own threads: one console processor) is not
//!   passed on either ([`SetThreadAffinityMask`]): it would take the thread
//!   off those cores, or put it on one processor of them.
//!
//!   A thread the card driver starts from the host's own side under Proton
//!   is not a Windows thread: it takes its creator's mask (Linux), which is
//!   all of the process's processors unless a bound thread created it. A host
//!   whose cores are all alike to the process binds nothing. A CPU whose
//!   fastest cores sit under several third-level caches of one size (a
//!   symmetric multi-CCD part) counts as all alike: binding the title to one
//!   CCD gave more long frames while streaming (#1802).
//! - `ccd`: as `fast`, but on such a CPU the title's threads are bound to the
//!   first CCD that holds all of the console's processors (the placement of
//!   #1223, for CPU-bound runs that gain from one shared cache).
//! - `title`: the process is not bound, and a mask of console processors is
//!   translated: each console processor is one host core, taken in the
//!   host's order, and the thread may run on every hardware thread of the
//!   cores its mask names. (The call as it was put the five recording
//!   threads on two cores and a half on Windows, which numbers a core's two
//!   hardware threads next to each other: the other hardware thread of a
//!   recording thread's core busy for 76 to 84% of its running time, kernel
//!   traces.) A host that cannot give each console processor
//!   a core of its own gets no placement.
//! - `free`: nothing is bound and no mask is passed on.
#![allow(non_snake_case)]
// Title code calls this through its import table, passing pointers the real
// API would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Mutex, OnceLock};

use crate::modules::files::host;
use crate::{HleModule, hle_export};

/// `GROUP_AFFINITY`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GroupAffinity {
    mask: usize,
    group: u16,
    reserved: [u16; 3],
}

/// Processors the console gives a title, numbered from 0.
const CONSOLE_PROCESSORS: usize = 14;

/// Why the host has no core for each console processor.
#[derive(Clone, Copy)]
enum NoCores {
    /// The host would not describe its cores.
    NotTold,
    /// Its processors are in more than one group: a thread's mask names
    /// processors of one group only.
    Groups,
    /// It has this many cores of its fastest kind, fewer than the console
    /// has processors.
    Few(usize),
}

/// The host's cores of its fastest kind in the host's order, as the mask of
/// each core's processors: the first [`CONSOLE_PROCESSORS`] of them, one
/// for each console processor.
fn cores() -> &'static Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    static CORES: OnceLock<Result<[u64; CONSOLE_PROCESSORS], NoCores>> = OnceLock::new();
    CORES.get_or_init(|| {
        let cores = host_cores();
        match &cores {
            Ok(cores) => tracing::info!(
                "thread placement: a console processor is a host core; console processors 0 to {} are the host's \
                 processors {}",
                CONSOLE_PROCESSORS - 1,
                cores.iter().map(|&core| listed(core)).collect::<Vec<_>>().join(", ")
            ),
            Err(why) => tracing::info!(
                "thread placement: the host has no core for each of the console's {CONSOLE_PROCESSORS} processors \
                 ({}); the title's placement of its threads is not passed on",
                match why {
                    NoCores::NotTold => "it would not describe its cores".to_owned(),
                    NoCores::Groups => "its processors are in more than one group".to_owned(),
                    NoCores::Few(cores) => format!("it has {cores} cores of its fastest kind"),
                }
            ),
        }
        cores
    })
}

/// `RelationProcessorCore`.
const CORE: u32 = 0;
/// `RelationCache`.
const CACHE: u32 = 2;

/// The host's description of itself by `relation`
/// (`GetLogicalProcessorInformationEx`): of each entry, its bytes.
fn described(relation: u32) -> Option<Vec<Vec<u8>>> {
    let describe = host!("kernel32.dll", "GetLogicalProcessorInformationEx": extern "system" fn(u32, *mut u8, *mut u32) -> i32);
    let mut len = 0u32;
    describe(relation, std::ptr::null_mut(), &mut len);
    // (In 8-byte words: the entries hold 8-byte masks.)
    let mut words = vec![0u64; (len as usize).div_ceil(8)];
    if len == 0 || describe(relation, words.as_mut_ptr().cast(), &mut len) == 0 {
        return None;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).take(len as usize).collect();
    let mut entries = Vec::new();
    let mut at = 0;
    while at + 8 <= bytes.len() {
        let size = word(&bytes, at + 4, 4) as usize;
        if size < 8 || at + size > bytes.len() {
            return None;
        }
        if word(&bytes, at, 4) as u32 == relation {
            entries.push(bytes[at..at + size].to_vec());
        }
        at += size;
    }
    Some(entries)
}

/// The `n` bytes of `bytes` at `at` as a number.
fn word(bytes: &[u8], at: usize, n: usize) -> u64 {
    bytes[at..at + n].iter().rev().fold(0u64, |v, &b| v << 8 | u64::from(b))
}

/// The host's cores: of each, its efficiency class and its processors.
fn classed_cores() -> Result<Vec<(u8, u64)>, NoCores> {
    /// A `SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX` of a core with one group:
    /// relationship and size, flags, efficiency class, 20 reserved bytes,
    /// the group count at 30, the group's mask at 32 and its number at 40.
    const ENTRY: usize = 48;
    let mut found = Vec::new();
    for entry in described(CORE).ok_or(NoCores::NotTold)? {
        if entry.len() < ENTRY {
            return Err(NoCores::NotTold);
        }
        if word(&entry, 30, 2) != 1 || word(&entry, 40, 2) != 0 {
            return Err(NoCores::Groups);
        }
        found.push((entry[9], word(&entry, 32, 8)));
    }
    Ok(found)
}

/// The processors under the largest L3 cache(s), restricted to the fastest core class.
///
/// On symmetric multi-CCD CPUs the equally sized L3 domains are unioned (the
/// cores are all alike), unless `one_domain` (`LARP_CORES=ccd`): then the
/// lowest-numbered domain is picked when it can provide all console
/// processors; otherwise the union is kept.
fn largest_cache_mask(caches: &[(u64, u64)], fast: u64, one_domain: bool) -> u64 {
    // Default mode takes the union; neither order nor duplicate records matter.
    if !one_domain {
        let mut largest = 0;
        let mut union = 0;
        for &(size, mask) in caches {
            let eligible = mask & fast;
            if eligible == 0 || size < largest {
                continue;
            }
            if size > largest {
                largest = size;
                union = 0;
            }
            union |= eligible;
        }
        return union;
    }
    let largest = caches
        .iter()
        .filter(|(_, mask)| *mask & fast != 0)
        .map(|(size, _)| *size)
        .max();
    let Some(largest) = largest else {
        return 0;
    };
    let mut masks: Vec<u64> = caches
        .iter()
        .filter(|(size, mask)| *size == largest && *mask & fast != 0)
        .map(|(_, mask)| *mask & fast)
        .collect();
    masks.sort_unstable();
    masks.dedup();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() > 1
        && let Some(mask) = masks
            .iter()
            .copied()
            .find(|mask| mask.count_ones() >= CONSOLE_PROCESSORS as u32)
    {
        return mask;
    }
    masks.into_iter().fold(0, |all, mask| all | mask)
}

struct Placement {
    title: u64,
    // Logical processors of strictly lower efficiency classes, not other CCDs.
    hybrid_background: u64,
    // One sibling per physical core on the larger-L3 X3D domain, then the smaller-L3 domain.
    preload_large: u64,
    preload_small: u64,
}

fn fast_mask(cores: &[(u8, u64)]) -> Option<u64> {
    let fastest = cores.iter().map(|core| core.0).max()?;
    Some(cores.iter().filter(|core| core.0 == fastest).fold(0, |all, core| all | core.1))
}

fn select(cores: &[(u8, u64)], caches: &[(u64, u64)], mode: Mode) -> Option<Placement> {
    if !matches!(mode, Mode::Fast | Mode::Ccd) {
        return None;
    }
    let fast = fast_mask(cores)?;
    let under = largest_cache_mask(caches, fast, mode == Mode::Ccd);
    let title = if under != 0 { under } else { fast };
    let (preload_large, preload_small) = preload_cores(cores, caches).unwrap_or_default();
    let hybrid_background = cores.iter().fold(0, |all, &(_, mask)| all | mask) & !fast;
    Some(Placement { title, hybrid_background, preload_large, preload_small })
}

// Only asymmetric two-domain L3 layouts (dual-CCD X3D). During startup warmup
// the title is waiting on pipeline compilation, so nvgpucomp64.dll workers
// benefit from the larger L3 (3D V-Cache) physical cores first and restore
// their affinity mask immediately after each compile.
fn preload_cores(cores: &[(u8, u64)], caches: &[(u64, u64)]) -> Option<(u64, u64)> {
    let &[(a, first), (b, second)] = caches else { return None };
    if a == b || a == 0 || b == 0 || first & second != 0 || first == 0 || second == 0 {
        return None;
    }
    let (large, small) = if a > b { (first, second) } else { (second, first) };
    let mut seen = 0;
    let mut large_cpus = 0;
    let mut small_cpus = 0;
    for &(_, core) in cores {
        let in_large = core & large != 0;
        let in_small = core & small != 0;
        if core == 0
            || core & seen != 0
            || (in_large && core & large != core)
            || (in_small && core & small != core)
            || (in_large && in_small)
        {
            return None;
        }
        seen |= core;
        let first_sibling = core & core.wrapping_neg();
        if in_large {
            large_cpus |= first_sibling;
        } else if in_small {
            small_cpus |= first_sibling;
        }
    }
    (seen == (first | second) && large_cpus != 0).then_some((large_cpus, small_cpus))
}

// GroupCount occupies two formerly reserved bytes. The older layout
// has one GroupMask at the same offset and reports zero in those bytes.
fn single_group_cache(entry: &[u8]) -> bool {
    word(entry, 16, 4) == 0 && word(entry, 38, 2) <= 1
}

/// Read the topology once for both the title and background compiles.
/// Incomplete cache records still allow the title's class-based fallback.
fn better(system: u64, allowed: u64) -> Option<(Placement, Option<usize>)> {
    let cores = classed_cores().ok()?;
    from_description(&cores, described(CACHE), system, allowed, mode())
}

fn from_description(
    cores: &[(u8, u64)],
    entries: Option<Vec<Vec<u8>>>,
    system: u64,
    allowed: u64,
    mode: Mode,
) -> Option<(Placement, Option<usize>)> {
    let mut complete = entries.is_some();
    let mut caches = Vec::new();
    for entry in entries.unwrap_or_default() {
        // Level, size, type and group count precede the first GROUP_AFFINITY.
        if entry.len() < 56 || entry[8] > 3 {
            complete = false;
            continue;
        }
        if entry[8] == 3 {
            if word(&entry, 48, 2) != 0 {
                complete = false;
                continue;
            }
            complete &= single_group_cache(&entry);
            caches.push((word(&entry, 12, 4), word(&entry, 40, 8)));
        }
    }
    // Free and title modes still size recording work, without binding threads.
    let selection = if mode == Mode::Ccd { Mode::Ccd } else { Mode::Fast };
    let mut placement = select(cores, &caches, selection)?;
    // Low-power cores may sit outside L3. Without L3, use one domain.
    let l3_union = caches.iter().fold(0, |all, cache| all | cache.1);
    complete &= caches.is_empty() || fast_mask(cores)? & !l3_union == 0;
    let count = if complete {
        // With the first CCD excluded, chosen() leaves the process unbound.
        // Include equal L3 domains, still excluding slower core classes.
        let wanted = if selection == Mode::Ccd && placement.title & allowed == 0 {
            select(cores, &caches, Mode::Fast)?.title
        } else {
            placement.title
        };
        physical_count(cores, wanted & allowed, system)
    } else {
        None
    };
    if !complete || cores.iter().fold(0, |all, core| all | core.1) != system {
        placement.preload_large = 0;
        placement.preload_small = 0;
    }
    // A partial/overlapping topology must not be used to decide worker affinity.
    if count.is_none() {
        placement.hybrid_background = 0;
    }
    Some((placement, count))
}

// Count each SMT pair once, even when only its second sibling is allowed.
// Incomplete topology keeps the build's previous default.
fn physical_count(cores: &[(u8, u64)], wanted: u64, system: u64) -> Option<usize> {
    let mut seen = 0;
    let mut count = 0;
    for &(_, mask) in cores {
        if mask == 0 || seen & mask != 0 {
            return None;
        }
        seen |= mask;
        count += usize::from(mask & wanted != 0);
    }
    (seen == system && system != 0).then_some(count)
}

/// What `LARP_CORES` asks for (the module's text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Fast,
    /// `fast`, with one CCD picked on a symmetric multi-CCD CPU.
    Ccd,
    Title,
    Free,
}

/// The mode, read when first asked ([`start`]).
fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let mode = parse_mode(std::env::var_os("LARP_CORES").as_deref());
        if mode == Mode::Free {
            tracing::info!("thread placement: LARP_CORES=free; nothing is bound");
        }
        mode
    })
}

/// `LARP_CORES` (`fast`, `title` or `free`), as [`larp_core::switch::word`]
/// reads it: anything else is [`Mode::Fast`].
fn parse_mode(value: Option<&std::ffi::OsStr>) -> Mode {
    match larp_core::switch::word_in("LARP_CORES", value, &["fast", "ccd", "title", "free"]) {
        Some("ccd") => Mode::Ccd,
        Some("title") => Mode::Title,
        Some("free") => Mode::Free,
        _ => Mode::Fast,
    }
}

/// Reads the mode and, in [`Mode::Fast`], which processors threads are
/// bound to, and has the layer's frame threads bound as they start. Called
/// once, before any title code runs.
pub fn start() {
    if let Some(bound) = bound_to() {
        larp_gpu::on_frame_thread(frame_thread);
        if larp_core::switch::asked("LARP_SHADOW_HYBRID_WORKERS") == Some(true)
            && let Some(host) = topology()
            && let Some(frame) = hybrid_shadow_frame_cpus(
                mode(), host.allowed, bound, host.placement.hybrid_background as usize,
            )
        {
            larp_gpu::set_shadow_frame_cpus(frame);
        }
        #[cfg(feature = "diagnostics")]
        larp_gpu::on_report(report);
    }
    if larp_core::switch::asked("LARP_BACKGROUND_QUIET") == Some(true) {
        let cpus = topology().and_then(|host| {
            let cores = classed_cores().ok()?;
            background_cpus(&cores, host.system as u64, host.allowed as u64, bound_to().unwrap_or(0) as u64)
        });
        match (topology(), cpus) {
            (Some(host), Some(cpus)) => larp_gpu::set_driver_thread_cpus(host.system, cpus as usize),
            _ => tracing::info!(
                "driver threads: LARP_BACKGROUND_QUIET needs {QUIET_PROCESSORS} processors in one group, all of them \
                 open to this process; the runtime's background threads are left alone"
            ),
        }
    }
}

/// With fewer processors, two of them are too large a share to give away.
const QUIET_PROCESSORS: u32 = 8;

/// The two processors for work that is no part of a frame, or none where
/// that is not safe to choose: the last two outside those the title is
/// `bound` to, which are cores of the slower kind or under the other cache;
/// with the title unbound, the last two of all, one core's hardware threads
/// where a core has two.
fn background_cpus(cores: &[(u8, u64)], system: u64, allowed: u64, bound: u64) -> Option<u64> {
    physical_count(cores, system, system)?;
    if allowed != system || system.count_ones() < QUIET_PROCESSORS {
        return None;
    }
    let outside = system & !bound;
    let from = if outside.count_ones() >= 2 { outside } else { system };
    // A core's hardware threads need not have numbers next to each other.
    let mut masks: Vec<u64> = cores.iter().map(|core| core.1 & from).filter(|&mask| mask != 0).collect();
    masks.sort_unstable_by_key(|mask| mask.leading_zeros());
    let mut chosen = 0u64;
    for mut core in masks {
        while core != 0 && chosen.count_ones() < 2 {
            let cpu = 1 << (63 - core.leading_zeros());
            chosen |= cpu;
            core ^= cpu;
        }
    }
    Some(chosen)
}

#[cfg(test)]
#[test]
fn background_work_gets_two_processors_the_title_needs_least() {
    let pairs = |n: u32| (0..n).map(|i| (0, 0b11u64 << (2 * i))).collect::<Vec<_>>();
    // Eight cores with two hardware threads each, nothing bound.
    assert_eq!(background_cpus(&pairs(8), 0xffff, 0xffff, 0), Some(0xc000));
    // The two hardware threads of a core numbered eight apart.
    let apart: Vec<_> = (0..8).map(|i| (0, 0x101u64 << i)).collect();
    assert_eq!(background_cpus(&apart, 0xffff, 0xffff, 0), Some(0x8080));
    // Eight cores with one each.
    let single: Vec<_> = (0..8).map(|i| (0, 1u64 << i)).collect();
    assert_eq!(background_cpus(&single, 0xff, 0xff, 0), Some(0xc0));
    // Two CCDs: the title on the first, or on the second.
    assert_eq!(background_cpus(&pairs(16), 0xffff_ffff, 0xffff_ffff, 0xffff), Some(0xc000_0000));
    assert_eq!(background_cpus(&pairs(16), 0xffff_ffff, 0xffff_ffff, 0xffff_0000), Some(0xc000));
    // Performance cores in front, four slower ones behind.
    let hybrid = [(1, 0b11), (1, 0b1100), (0, 1 << 4), (0, 1 << 5), (0, 1 << 6), (0, 1 << 7)];
    assert_eq!(background_cpus(&hybrid, 0xff, 0xff, 0x0f), Some(0xc0));
    // One processor outside is too few: the last two of all.
    assert_eq!(background_cpus(&single, 0xff, 0xff, 0x7f), Some(0xc0));
    // 64 processors, the most one group holds.
    assert_eq!(background_cpus(&pairs(32), u64::MAX, u64::MAX, 0), Some(0b11 << 62));
    // Too few processors, a process held to some of them, cores not all told.
    assert_eq!(background_cpus(&pairs(3), 0x3f, 0x3f, 0), None);
    assert_eq!(background_cpus(&pairs(8), 0xffff, 0x0fff, 0), None);
    assert_eq!(background_cpus(&pairs(7), 0xffff, 0xffff, 0), None);
}

/// Only a real lower-efficiency class visible to the process justifies
/// leaving extra wide workers unbound. An explicit CCD preference, unknown
/// topology, or a homogeneous SMT part keeps the original placement.
fn hybrid_shadow_frame_cpus(mode: Mode, allowed: usize, bound: usize, background: usize) -> Option<usize> {
    (mode == Mode::Fast
        && bound != 0
        && bound & !allowed == 0
        && background & allowed != 0
        && bound == (allowed & !background))
        .then_some(bound.count_ones() as usize)
}

#[cfg(test)]
#[test]
fn hybrid_shadow_worker_budget_requires_a_real_separate_allowed_class() {
    let hybrid = [(2, 0x03u64), (2, 0x0c), (1, 0x10), (1, 0x20)];
    assert_eq!(select(&hybrid, &[], Mode::Fast).unwrap().hybrid_background, 0x30);
    assert_eq!(from_description(&hybrid, None, 0x3f, 0x3f, Mode::Fast)
        .unwrap().0.hybrid_background, 0, "incomplete topology retains original policy");
    let homogeneous = [(2, 0x03u64), (2, 0x0c), (2, 0x30)];
    assert_eq!(select(&homogeneous, &[], Mode::Fast).unwrap().hybrid_background, 0);
    for (mode, allowed, bound, background, expected) in [
        (Mode::Fast, 0x00ff_ffff, 0x0000_00ff, 0x00ff_ff00, Some(8)),
        (Mode::Fast, 0x0000_0f0f, 0x0000_000f, 0x0000_ff00, Some(4)),
        (Mode::Fast, 0x0000_00ff, 0x0000_00ff, 0x0000_ff00, None),
        (Mode::Fast, 0x0000_ffff, 0x0000_00ff, 0, None),
        (Mode::Fast, 0x0000_ffff, 0x0000_01ff, 0x0000_ff00, None),
        (Mode::Fast, 0x0000_ffff, 0x0000_000f, 0x0000_ff00, None), // smaller cache domain
        (Mode::Fast, 0x0000_0fff, 0x0000_ffff, 0x0000_ff00, None),
        (Mode::Fast, 0x0000_ffff, 0, 0x0000_ff00, None),
        (Mode::Ccd, 0x0000_ffff, 0x0000_00ff, 0x0000_ff00, None),
        (Mode::Title, 0x0000_ffff, 0x0000_00ff, 0x0000_ff00, None),
        (Mode::Free, 0x0000_ffff, 0x0000_00ff, 0x0000_ff00, None),
    ] {
        assert_eq!(hybrid_shadow_frame_cpus(mode, allowed, bound, background), expected);
    }
}

/// The processors the title's threads and the layer's frame threads are
/// bound to (the module's text): in [`Mode::Fast`] the host's better cores
/// within the process's processors, where they are fewer than those;
/// otherwise none, and nothing is bound.
fn bound_to() -> Option<usize> {
    static BOUND: OnceLock<Option<usize>> = OnceLock::new();
    *BOUND.get_or_init(|| if matches!(mode(), Mode::Fast | Mode::Ccd) { chosen() } else { None })
}

struct Topology {
    allowed: usize,
    system: usize,
    placement: Placement,
    fast: Option<usize>,
}

/// Physical cores in the preferred domain available to this process at startup.
/// Returns None for incomplete processor-group or cache data, including
/// reported L3 domains that leave any fastest-class processor uncovered.
pub fn fast_core_count() -> Option<usize> {
    topology()?.fast
}

fn topology() -> Option<&'static Topology> {
    static HOST: OnceLock<Option<Topology>> = OnceLock::new();
    HOST.get_or_init(discover).as_ref()
}

fn discover() -> Option<Topology> {
    let process = host!("kernel32.dll", "GetCurrentProcess": extern "system" fn() -> *mut c_void)();
    let get = host!("kernel32.dll", "GetProcessAffinityMask": extern "system" fn(*mut c_void, *mut usize, *mut usize) -> i32);
    let (mut allowed, mut system) = (0usize, 0usize);
    if get(process, &mut allowed, &mut system) == 0 {
        tracing::warn!("thread placement: the host would not say the process's processors; nothing is bound");
        return None;
    }
    let Some((placement, fast)) = better(system as u64, allowed as u64) else {
        tracing::info!("thread placement: the host does not describe its cores in one group; nothing is bound");
        return None;
    };
    Some(Topology { allowed, system, placement, fast })
}

fn chosen() -> Option<usize> {
    let host = topology()?;
    let allowed = host.allowed;
    let system = host.system;
    let placement = &host.placement;
    // (Inside what the process was started with.)
    let wanted = placement.title & allowed as u64;
    if wanted == 0 || wanted == allowed as u64 {
        tracing::info!(
            processors = listed(allowed as u64),
            "thread placement: the host's cores are all alike to the process; nothing is bound"
        );
        return None;
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    if allowed == system && placement.preload_large != 0 {
        larp_gpu::set_preload_cores(
            system,
            placement.preload_large as usize,
            placement.preload_small as usize,
        );
    }
    tracing::info!(
        bound = listed(wanted),
        free = listed(allowed as u64),
        "thread placement: the title's threads and the layer's frame threads are bound to the host's better cores \
         as each starts; the process mask is unchanged"
    );
    Some(wanted as usize)
}

/// Whose a bound thread is.
#[derive(Clone, Copy)]
enum Side {
    Title,
    Layer,
}

/// Threads bound so far: the title's, the layer's frame threads; and binds
/// the host refused.
static BOUND_THREADS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// Binds `thread` to [`bound_to`]'s processors, if any.
fn bind(thread: *mut c_void, side: Side) {
    let Some(mask) = bound_to() else { return };
    let set = host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize);
    if set(thread, mask) == 0 {
        if BOUND_THREADS[2].fetch_add(1, Relaxed) == 0 {
            tracing::warn!(
                error = %std::io::Error::last_os_error(),
                "thread placement: the host refused to bind a thread; it runs on all of the process's processors"
            );
        }
        return;
    }
    BOUND_THREADS[side as usize].fetch_add(1, Relaxed);
}

fn current_thread() -> *mut c_void {
    host!("kernel32.dll", "GetCurrentThread": extern "system" fn() -> *mut c_void)()
}

/// MXCSR flush-to-zero (results) and denormals-are-zero (inputs) bits.
const FTZ_DAZ: u32 = 0x8000 | 0x0040;

/// `LARP_DENORMALS` (`keep` or `flush`), as [`larp_core::switch::word`] reads
/// it: defaults to `keep` (`false`); only `"flush"` opts into MXCSR
/// `FTZ | DAZ`. Unknown non-empty values warn and keep the default.
fn parse_denormals(value: Option<&std::ffi::OsStr>) -> bool {
    matches!(
        larp_core::switch::word_in("LARP_DENORMALS", value, &["flush", "keep"]),
        Some("flush")
    )
}

/// Whether LARP-owned title and XMA decoder threads opt into FTZ_DAZ: off (keep) by default;
/// `LARP_DENORMALS=flush` enables it.
fn flush_denormals() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let flush = parse_denormals(std::env::var_os("LARP_DENORMALS").as_deref());
        if flush {
            tracing::info!(
                flush,
                "LARP title/audio threads: flushing x86_64 denormal floats to zero (MXCSR FTZ|DAZ; LARP_DENORMALS=flush)"
            );
        } else {
            tracing::info!(
                flush,
                "LARP title/audio threads: keeping default IEEE denormal float mode (LARP_DENORMALS=flush opts in)"
            );
        }
        flush
    })
}

/// Sets `x86_64` `MXCSR` flush-to-zero and denormals-are-zero (`FTZ | DAZ`) on
/// the calling thread when opted in via `LARP_DENORMALS=flush`; a no-op under
/// the default `keep` mode.
pub(crate) fn apply_thread_denormal_mode() {
    if !flush_denormals() {
        return;
    }
    #[cfg(target_arch = "x86_64")]
    {
        let mut csr = 0u32;
        // SAFETY: reads and updates this thread's SSE control word; only FTZ/DAZ bits are set.
        unsafe {
            std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack));
            csr |= FTZ_DAZ;
            std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const csr, options(nostack));
        }
    }
}

/// Sets flush-to-zero and denormals-are-zero on a suspended thread's
/// floating-point context (`SetThreadContext`) before resuming, preserving the
/// caller's Win32 start routine.
#[cfg(target_arch = "x86_64")]
fn set_thread_float_mode(thread: *mut c_void) {
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CONTEXT, CONTEXT_FLOATING_POINT_AMD64, GetThreadContext, SetThreadContext,
    };

    #[repr(C, align(16))]
    struct AlignedContext(CONTEXT);

    // SAFETY: `CONTEXT` is plain data; 16-byte alignment is required by `GetThreadContext`.
    let mut ctx = AlignedContext(unsafe { std::mem::zeroed() });
    ctx.0.ContextFlags = CONTEXT_FLOATING_POINT_AMD64;
    // SAFETY: `thread` is a live suspended thread handle and `ctx` is 16-byte aligned.
    if unsafe { GetThreadContext(thread, &raw mut ctx.0) } == 0 {
        tracing::debug!(
            error = %std::io::Error::last_os_error(),
            "thread float mode: GetThreadContext failed"
        );
        return;
    }
    ctx.0.MxCsr |= FTZ_DAZ;
    // SAFETY: `FltSave` is the active union member when `CONTEXT_FLOATING_POINT_AMD64` is set.
    unsafe { ctx.0.Anonymous.FltSave.MxCsr |= FTZ_DAZ };
    // SAFETY: `ctx` was initialized by `GetThreadContext` and remains 16-byte aligned.
    if unsafe { SetThreadContext(thread, &raw const ctx.0) } == 0 {
        tracing::debug!(
            error = %std::io::Error::last_os_error(),
            "thread float mode: SetThreadContext failed"
        );
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn set_thread_float_mode(_thread: *mut c_void) {}

/// Binds the calling thread, one that runs title code, where the title's
/// threads run (the module's text), and applies opt-in `LARP_DENORMALS=flush`
/// MXCSR bits when enabled ([`apply_thread_denormal_mode`]). Called first by
/// such a thread.
pub fn title_thread() {
    apply_thread_denormal_mode();
    bind(current_thread(), Side::Title);
}

/// [`title_thread`] for a thread of the layer's that does a frame's work
/// (`larp_gpu::on_frame_thread`).
fn frame_thread() {
    bind(current_thread(), Side::Layer);
}

/// The report's line, when threads were bound since the last one.
#[cfg(feature = "diagnostics")]
fn report() {
    static SAID: Mutex<[u64; 3]> = Mutex::new([0; 3]);
    let now: [u64; 3] = std::array::from_fn(|i| BOUND_THREADS[i].load(Relaxed));
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if *said == now {
        return;
    }
    *said = now;
    tracing::debug!(
        "thread placement: bound to the better cores so far: {} title threads, {} of the layer's frame threads; \
         {} binds refused",
        now[0],
        now[1],
        now[2]
    );
}

/// `CREATE_SUSPENDED`.
const CREATE_SUSPENDED: u32 = 4;
const ERROR_OPERATION_ABORTED: u32 = 995;
const ERROR_INVALID_PARAMETER: u32 = 87;

fn resume_created_thread(
    thread: *mut c_void,
    flags: u32,
    resume: impl FnOnce(*mut c_void) -> u32,
    terminate: impl FnOnce(*mut c_void),
    close: impl FnOnce(*mut c_void),
) -> bool {
    if flags & CREATE_SUSPENDED != 0 {
        return true;
    }
    if resume(thread) == u32::MAX {
        terminate(thread);
        close(thread);
        false
    } else {
        true
    }
}

/// A title image's new thread, bound where the title's threads run (the
/// module's text) before it runs: created suspended, bound, then let go
/// unless the title asked for it suspended.
pub extern "system" fn CreateThread(
    attributes: *const c_void,
    stack: usize,
    start: *const c_void,
    parameter: *mut c_void,
    flags: u32,
    id: *mut u32,
) -> *mut c_void {
    let create = host!("kernel32.dll", "CreateThread": extern "system" fn(*const c_void, usize, *const c_void, *mut c_void, u32, *mut u32) -> *mut c_void);
    let need_bind = bound_to().is_some();
    let need_float = !start.is_null() && flush_denormals();
    if !need_bind && !need_float {
        return create(attributes, stack, start, parameter, flags, id);
    }
    let thread = create(attributes, stack, start, parameter, flags | CREATE_SUSPENDED, id);
    if thread.is_null() {
        return thread;
    }
    if need_bind {
        bind(thread, Side::Title);
    }
    if need_float {
        set_thread_float_mode(thread);
    }
    let mut resume_error = 0;
    if !resume_created_thread(
        thread,
        flags,
        |thread| {
            let resumed = host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32)(thread);
            if resumed == u32::MAX {
                resume_error = host!("kernel32.dll", "GetLastError": extern "system" fn() -> u32)();
            }
            resumed
        },
        |thread| {
            let terminate = host!("kernel32.dll", "TerminateThread": extern "system" fn(*mut c_void, u32) -> i32);
            if terminate(thread, ERROR_OPERATION_ABORTED) == 0 {
                let error = host!("kernel32.dll", "GetLastError": extern "system" fn() -> u32)();
                tracing::warn!(error, "thread placement: TerminateThread failed after ResumeThread failure");
            }
        },
        |thread| {
            host!("kernel32.dll", "CloseHandle": extern "system" fn(*mut c_void) -> i32)(thread);
        },
    ) {
        tracing::warn!(error = resume_error, "thread placement: ResumeThread failed; aborting title thread creation");
        host!("kernel32.dll", "SetLastError": extern "system" fn(u32))(resume_error);
        return std::ptr::null_mut();
    }
    thread
}

fn place_affinity_mask(
    mode: Mode,
    mask: usize,
    place_title: impl FnOnce(u64) -> Placed,
) -> Placed {
    if mask == 0 {
        return Placed::AsItIs;
    }
    match mode {
        Mode::Title => place_title(mask as u64),
        Mode::Fast | Mode::Ccd | Mode::Free => Placed::Dropped,
    }
}

fn apply_affinity_mask(
    thread: *mut c_void,
    mask: usize,
    action: Placed,
    set: impl FnOnce(*mut c_void, usize) -> usize,
    current: impl FnOnce(*mut c_void) -> usize,
    note: impl FnOnce(u64, Option<u64>, bool),
) -> usize {
    match action {
        Placed::AsItIs => set(thread, mask),
        Placed::Host(host_mask) => {
            let previous = set(thread, host_mask as usize);
            note(mask as u64, Some(host_mask), previous != 0);
            previous
        }
        Placed::Dropped => {
            note(mask as u64, None, true);
            current(thread)
        }
    }
}

/// The mask `thread` currently runs on, as `SetThreadAffinityMask` would have
/// returned had it changed it (`0` if `thread` is not a valid thread handle).
fn current_thread_mask(thread: *mut c_void) -> usize {
    let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
    let mut previous = GroupAffinity { mask: 0, group: 0, reserved: [0; 3] };
    if get(thread, &mut previous) == 0 { 0 } else { previous.mask }
}

/// A title image's mask for a thread: in [`Mode::Fast`], [`Mode::Ccd`] and
/// [`Mode::Free`] not passed on (the module's text; the answer is the mask
/// the thread already has); in [`Mode::Title`] translated from console
/// processors to host cores just like [`SetThreadGroupAffinity`].
pub extern "system" fn SetThreadAffinityMask(thread: *mut c_void, mask: usize) -> usize {
    let action = place_affinity_mask(mode(), mask, placed);
    apply_affinity_mask(
        thread,
        mask,
        action,
        |thread, mask| {
            host!("kernel32.dll", "SetThreadAffinityMask": extern "system" fn(*mut c_void, usize) -> usize)(
                thread, mask,
            )
        },
        current_thread_mask,
        said,
    )
}

fn host_cores() -> Result<[u64; CONSOLE_PROCESSORS], NoCores> {
    // (efficiency class, the core's processors)
    let found = classed_cores()?;
    // On a host with two kinds of core, the faster kind (the higher class).
    let fastest = found.iter().map(|core| core.0).max().ok_or(NoCores::NotTold)?;
    let mut masks: Vec<u64> = found.iter().filter(|core| core.0 == fastest && core.1 != 0).map(|core| core.1).collect();
    masks.sort_unstable_by_key(|mask| mask.trailing_zeros());
    if masks.len() < CONSOLE_PROCESSORS {
        return Err(NoCores::Few(masks.len()));
    }
    Ok(std::array::from_fn(|k| masks[k]))
}

/// The processors of `mask` as text: "8-12", "0-7, 13".
fn listed(mask: u64) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut n = 0;
    while n < 64 {
        if mask >> n & 1 == 0 {
            n += 1;
            continue;
        }
        let first = n;
        while n < 64 && mask >> n & 1 == 1 {
            n += 1;
        }
        out.push(if n - 1 == first { format!("{first}") } else { format!("{first}-{}", n - 1) });
    }
    out.join(", ")
}

/// What the layer does with a mask the title places a thread with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Placed {
    /// A mask of console processors, in [`Mode::Title`]: these host processors.
    Host(u64),
    /// Not passed on: in [`Mode::Fast`], [`Mode::Ccd`], [`Mode::Free`], or in
    /// [`Mode::Title`] when the host has no core for each console processor.
    Dropped,
    /// Passed to the host as it is: `mask == 0`, or in [`Mode::Title`] a mask
    /// naming processors past the console's (the title's mask of "all", built
    /// from the host's own count).
    AsItIs,
}

fn placed(mask: u64) -> Placed {
    if mask == 0 || mask >> CONSOLE_PROCESSORS != 0 {
        return Placed::AsItIs;
    }
    match cores() {
        Ok(cores) => Placed::Host(
            (0..CONSOLE_PROCESSORS).filter(|k| mask >> k & 1 == 1).fold(0, |host, k| host | cores[k]),
        ),
        Err(_) => Placed::Dropped,
    }
}

#[inline]
fn place_group_affinity_mask(
    mode: Mode,
    group: u16,
    mask: u64,
    active_groups: u16,
) -> Option<Placed> {
    if mask == 0 {
        return Some(Placed::AsItIs);
    }
    if group >= active_groups || (mode == Mode::Title && group != 0) {
        return None;
    }
    Some(match mode {
        Mode::Title => placed(mask),
        Mode::Fast | Mode::Ccd | Mode::Free => Placed::Dropped,
    })
}

#[inline]
fn host_group_affinity(mask: u64) -> GroupAffinity {
    GroupAffinity {
        mask: mask as usize,
        group: 0,
        reserved: [0; 3],
    }
}

/// Says each mask of console processors the title places threads with once,
/// with what became of it.
fn said(mask: u64, host: Option<u64>, done: bool) {
    static SAID: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(&mask) {
        return;
    }
    said.push(mask);
    match host {
        Some(host) => tracing::debug!(
            console = listed(mask),
            host = listed(host),
            accepted = done,
            "thread placement: the title places a thread on console processors; it runs on the host's"
        ),
        None => tracing::debug!(console = listed(mask), "thread placement: the title places a thread on console processors; not passed on"),
    }
}

/// The title's placement of a thread: not passed on, or translated from the
/// console's processors to the host's, by the mode (the module's text).
pub extern "system" fn SetThreadGroupAffinity(
    thread: *mut c_void,
    affinity: *const GroupAffinity,
    previous: *mut GroupAffinity,
) -> i32 {
    let set = host!("kernel32.dll", "SetThreadGroupAffinity": extern "system" fn(*mut c_void, *const GroupAffinity, *mut GroupAffinity) -> i32);
    if affinity.is_null() {
        return set(thread, affinity, previous);
    }
    // SAFETY: the title passes a `GROUP_AFFINITY`.
    let asked = unsafe { affinity.read_unaligned() };
    let mode = mode();
    // Validate nonzero host groups before suppressing the call; group 0 always
    // exists, and the title mode supports only that group.
    let active_groups = if asked.mask == 0 || asked.group == 0 || mode == Mode::Title {
        1
    } else {
        host!("kernel32.dll", "GetActiveProcessorGroupCount": extern "system" fn() -> u16)()
    };
    let Some(placed) =
        place_group_affinity_mask(mode, asked.group, asked.mask as u64, active_groups)
    else {
        host!("kernel32.dll", "SetLastError": extern "system" fn(u32))(ERROR_INVALID_PARAMETER);
        return 0;
    };
    match placed {
        Placed::AsItIs => set(thread, affinity, previous),
        Placed::Host(mask) => {
            // Host topology discovery currently supports only processor group 0.
            let host = host_group_affinity(mask);
            let done = set(thread, &host, previous);
            said(asked.mask as u64, Some(mask), done != 0);
            done
        }
        Placed::Dropped => {
            // Validate the thread handle even when the caller does not request
            // the previous affinity.
            let get = host!("kernel32.dll", "GetThreadGroupAffinity": extern "system" fn(*mut c_void, *mut GroupAffinity) -> i32);
            let mut current = std::mem::MaybeUninit::<GroupAffinity>::uninit();
            let out = if previous.is_null() {
                current.as_mut_ptr()
            } else {
                previous
            };
            let ok = get(thread, out);
            said(asked.mask as u64, None, ok != 0);
            if previous.is_null() && ok != 0 {
                1
            } else {
                ok
            }
        }
    }
}

pub(crate) fn module() -> HleModule {
    HleModule {
        name: "placement",
        dlls: &[
            "kernel32.dll",
            "kernelbase.dll",
            "api-ms-win-core-processtopology-*",
            "api-ms-win-core-processthreads-*",
        ],
        exports: vec![hle_export!(SetThreadGroupAffinity), hle_export!(SetThreadAffinityMask), hle_export!(CreateThread)],
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CONSOLE_PROCESSORS, CREATE_SUSPENDED, Mode, Placed, apply_affinity_mask, current_thread,
        current_thread_mask, host_group_affinity, largest_cache_mask, parse_mode,
        place_affinity_mask, place_group_affinity_mask, placed,
        resume_created_thread,
    };
    use std::ffi::c_void;
    use std::ffi::OsStr;

    /// A 5950X / 7950X / 9950X: two CCDs of 8 cores (16 processors) under
    /// two 32 MiB caches.
    const FIRST: u64 = 0xffff;
    const SECOND: u64 = 0xffff_0000;

    fn cache(mask: u64) -> Vec<u8> {
        let mut entry = vec![0; 56];
        entry[8] = 3;
        entry[12..16].copy_from_slice(&(32u32 << 20).to_le_bytes());
        entry[40..48].copy_from_slice(&mask.to_le_bytes());
        entry
    }

    #[test]
    fn recording_count_requires_complete_cache_data_and_respects_available_fast_cores() {
        let mut cores: Vec<_> = (0..16).map(|i| (1, 3u64 << (2 * i))).collect();
        let system = FIRST | SECOND;
        let count = |entries, allowed| {
            super::from_description(&cores, entries, system, allowed, Mode::Ccd).unwrap().1
        };
        assert_eq!(count(None, FIRST), None);
        assert_eq!(count(Some(vec![cache(FIRST), vec![0; 55]]), FIRST), None);
        assert_eq!(count(Some(vec![cache(FIRST)]), FIRST), None);
        let both = || Some(vec![cache(FIRST), cache(SECOND)]);
        assert_eq!(count(both(), system), Some(8));
        assert_eq!(count(both(), SECOND), Some(8));

        cores.truncate(8);
        cores.extend((16..32).map(|i| (0, 1u64 << i)));
        for (allowed, expected) in [(SECOND, 0), (FIRST, 8)] {
            let (_, fast) = super::from_description(
                &cores, Some(vec![cache(system)]), system, allowed, Mode::Ccd,
            ).unwrap();
            assert_eq!(fast, Some(expected));
        }
    }

    #[test]
    fn recording_cores_follow_class_cache_and_process_affinity() {
        let recording = |cores: &[(u8, u64)], system, entries| {
            super::from_description(cores, Some(entries), system, system, Mode::Fast).unwrap().1
        };
        // Six SMT P-cores, eight E-cores and two low-power E-cores outside L3.
        let mut hybrid: Vec<_> = (0..6).map(|i| (2, 3u64 << (2 * i))).collect();
        hybrid.extend((12..20).map(|i| (1, 1u64 << i)));
        hybrid.extend((20..22).map(|i| (0, 1u64 << i)));
        assert_eq!(recording(&hybrid, 0x3f_ffff, vec![cache(0x0f_ffff)]), Some(6));
        assert_eq!(recording(&hybrid, 0x3f_ffff, vec![cache(0x3f_ffff)]), Some(6));
        // Four single-threaded P-cores and four low-power E-cores.
        let mobile: Vec<_> = (0..8).map(|i| (u8::from(i < 4), 1u64 << i)).collect();
        assert_eq!(recording(&mobile, 0xff, vec![cache(0x0f)]), Some(4));
        assert_eq!(recording(&mobile, 0xff, vec![cache(0x07)]), None);
        assert_eq!(recording(&mobile, 0xff, vec![]), Some(4));

        let count = |p: usize, e: usize, caches: &[(u64, u64)], allowed: u64, mode| {
            let mut cores: Vec<_> = (0..p).map(|i| (1, 3u64 << (2 * i))).collect();
            cores.extend((0..e).map(|i| (0, 1u64 << (2 * p + i))));
            let title = super::select(&cores, caches, mode).unwrap().title;
            super::physical_count(&cores, title & allowed, (1 << (2 * p + e)) - 1)
        };
        for (p, e) in [(4, 0), (6, 0), (8, 0), (6, 8), (8, 16)] {
            assert_eq!(count(p, e, &[], u64::MAX, Mode::Fast), Some(p));
        }
        let x3d = [(32, 0xffff), (96, 0xffff0000)];
        let symmetric = [(32, 0xffff), (32, 0xffff0000)];
        assert_eq!(count(16, 0, &x3d, u64::MAX, Mode::Fast), Some(8));
        assert_eq!(count(16, 0, &symmetric, u64::MAX, Mode::Fast), Some(16));
        assert_eq!(count(16, 0, &symmetric, u64::MAX, Mode::Ccd), Some(8));
        assert_eq!(count(16, 0, &x3d, 0x0aaaffff, Mode::Fast), Some(6));
        assert_eq!(count(8, 16, &[], 0xffff00aa, Mode::Fast), Some(4));
        assert_eq!(count(8, 16, &[], 0xffff0000, Mode::Fast), Some(0));
        assert_eq!(super::physical_count(&[(1, 3)], 3, 15), None);
        assert_eq!(super::physical_count(&[(1, 3), (1, 2)], 3, 3), None);
    }

    #[test]
    fn cores_mode_reads_each_word_whatever_its_case() {
        let mode = |v: &str| parse_mode(Some(OsStr::new(v)));
        assert_eq!(parse_mode(None), Mode::Fast, "unset");
        assert_eq!(mode("fast"), Mode::Fast);
        assert_eq!(mode("title"), Mode::Title);
        assert_eq!(mode("free"), Mode::Free);
        assert_eq!(mode("FREE"), Mode::Free);
        assert_eq!(mode(" Title\r"), Mode::Title);
        assert_eq!(mode("ccd"), Mode::Ccd);
        assert_eq!(mode(" CCD\r"), Mode::Ccd);
    }

    #[test]
    fn cores_mode_reads_empty_and_other_values_as_fast() {
        let mode = |v: &str| parse_mode(Some(OsStr::new(v)));
        for value in ["", " ", "fre", "freely", "1"] {
            assert_eq!(mode(value), Mode::Fast, "{value:?}");
        }
    }

    #[test]
    fn failed_resume_terminates_and_closes_the_new_thread() {
        let thread = std::ptr::NonNull::<c_void>::dangling().as_ptr();
        let events = std::cell::RefCell::new(Vec::new());
        assert!(!resume_created_thread(
            thread,
            0,
            |_| u32::MAX,
            |handle| {
                assert_eq!(handle, thread);
                events.borrow_mut().push("terminate");
            },
            |handle| {
                assert_eq!(handle, thread);
                events.borrow_mut().push("close");
            },
        ));
        assert_eq!(*events.borrow(), ["terminate", "close"]);
    }

    #[test]
    fn caller_suspended_threads_are_not_resumed_terminated_or_closed() {
        let thread = std::ptr::NonNull::<c_void>::dangling().as_ptr();
        assert!(resume_created_thread(
            thread,
            CREATE_SUSPENDED,
            |_| panic!("a caller-suspended thread must stay suspended"),
            |_| panic!("a caller-suspended thread must not be terminated"),
            |_| panic!("a caller-suspended thread must stay open"),
        ));
    }

    #[test]
    fn legacy_and_current_single_group_cache_records_are_usable() {
        let mut entry = [0u8; 56];
        entry[8] = 3;
        entry[40..48].copy_from_slice(&FIRST.to_le_bytes());
        for groups in [1u16, 2, 0] {
            entry[38..40].copy_from_slice(&groups.to_le_bytes());
            assert_eq!(super::single_group_cache(&entry), groups < 2, "{groups}");
        }
        entry[16] = 1;
        assert!(!super::single_group_cache(&entry));
    }

    #[test]
    fn both_cache_orders_and_both_chiplet_layouts_pick_large_l3_first_with_one_sibling_per_core() {
        let cores: Vec<_> = (0..16).rev().map(|i| (0, 3 << (2 * i))).collect();
        for (big, small, large_cpus, small_cpus) in [
            (FIRST, SECOND, 0x5555, 0x5555_0000),
            (SECOND, FIRST, 0x5555_0000, 0x5555),
        ] {
            let a = (96 << 20, big);
            let b = (32 << 20, small);
            for caches in [[a, b], [b, a]] {
                for mode in [parse_mode(None), Mode::Fast, Mode::Ccd] {
                    let p = super::select(&cores, &caches, mode).unwrap();
                    assert_eq!(p.title, big);
                    assert_eq!(p.preload_large, large_cpus);
                    assert_eq!(p.preload_small, small_cpus);
                }
                for mode in [Mode::Title, Mode::Free] {
                    assert!(super::select(&cores, &caches, mode).is_none());
                }
            }
        }
    }

    #[test]
    fn preload_still_prefers_larger_l3_domain_when_fastest_class_is_on_smaller_cache() {
        let caches = [(96 << 20, FIRST), (32 << 20, SECOND)];
        let mut cores: Vec<_> = (0..8)
            .flat_map(|i| [(0, 0x101 << i), (0, 0x101_0000 << i)])
            .collect();
        cores[1].0 = 1;
        let p = super::select(&cores, &caches, Mode::Fast).unwrap();
        assert_eq!(p.title, 0x101_0000);
        assert_eq!(p.preload_large, 0xff);
        assert_eq!(p.preload_small, 0xff_0000);
    }

    #[test]
    fn incomplete_overlapping_or_uniform_topology_has_no_preload_processors() {
        let cores = [(0, FIRST), (0, SECOND)];
        let a = (96 << 20, FIRST);
        let b = (32 << 20, SECOND);
        let preload = |cores: &[(u8, u64)], caches: &[(u64, u64)]| {
            let p = super::select(cores, caches, Mode::Fast).unwrap();
            (p.preload_large, p.preload_small)
        };
        assert_eq!(preload(&cores, &[a, b]), (1, 1 << 16));
        for caches in [
            &[a][..], &[a, b, b], &[a, (a.0, SECOND)], &[a, (0, SECOND)],
            &[a, (b.0, SECOND | 1)], &[a, (b.0, SECOND & !(1 << 16))],
        ] {
            assert_eq!(preload(&cores, caches), (0, 0));
        }
        assert_eq!(preload(&cores[..1], &[a, b]), (0, 0));
        assert_eq!(preload(&[(0, FIRST | SECOND)], &[a, b]), (0, 0));
        assert_eq!(preload(&[(0, FIRST), (0, SECOND), (0, 1)], &[a, b]), (0, 0));
    }

    #[test]
    fn fast_mode_unions_only_eligible_largest_domains() {
        let caches = [(32, 0x03), (64, 0x1c), (128, 0xc0), (64, 0x70), (64, 0x1c)];
        assert_eq!(largest_cache_mask(&caches, 0x3f, false), 0x3c);
        assert_eq!(largest_cache_mask(&caches, 0, false), 0);
    }

    #[test]
    fn symmetric_l3_domains_are_all_alike_by_default() {
        // #1802: binding the title to one CCD gave more long frames.
        assert_eq!(
            largest_cache_mask(&[(32, SECOND), (32, FIRST)], FIRST | SECOND, false),
            FIRST | SECOND
        );
    }

    #[test]
    fn symmetric_l3_domains_choose_one_console_sized_domain_with_ccd() {
        assert_eq!(
            largest_cache_mask(&[(32, SECOND), (32, FIRST)], FIRST | SECOND, true),
            FIRST
        );
    }

    #[test]
    fn symmetric_l3_domains_smaller_than_console_keep_the_union() {
        let first = 0x0fff;
        let second = 0x0fff_0000;
        for one_domain in [false, true] {
            assert_eq!(
                largest_cache_mask(&[(32, first), (32, second)], first | second, one_domain),
                first | second
            );
        }
    }

    #[test]
    fn symmetric_l3_tie_uses_the_exact_console_processor_threshold() {
        let fourteen = (1u64 << CONSOLE_PROCESSORS) - 1;
        let second_fourteen = fourteen << 16;
        assert_eq!(
            largest_cache_mask(&[(32, second_fourteen), (32, fourteen)], fourteen | second_fourteen, true),
            fourteen
        );

        let thirteen = (1u64 << (CONSOLE_PROCESSORS - 1)) - 1;
        let second_thirteen = thirteen << 16;
        assert_eq!(
            largest_cache_mask(&[(32, second_thirteen), (32, thirteen)], thirteen | second_thirteen, true),
            thirteen | second_thirteen
        );
    }

    #[test]
    fn unequal_l3_sizes_keep_the_largest_domain() {
        // An X3D part: the stacked-cache CCD, in either mode.
        for one_domain in [false, true] {
            assert_eq!(
                largest_cache_mask(&[(32, FIRST), (96, SECOND)], FIRST | SECOND, one_domain),
                SECOND
            );
        }
    }

    #[test]
    fn a_single_largest_l3_domain_keeps_existing_selection() {
        let larger_cache = 0x0fff;
        let smaller_cache = 0xffff_0000;
        for one_domain in [false, true] {
            assert_eq!(
                largest_cache_mask(&[(96, larger_cache), (32, smaller_cache)], larger_cache | smaller_cache, one_domain),
                larger_cache
            );
        }
    }

    #[test]
    fn selected_l3_mask_is_limited_to_the_fastest_class() {
        let first = 0xffff;
        let fastest = 0x00ff;
        assert_eq!(largest_cache_mask(&[(96, first)], fastest, false), fastest);
    }

    #[test]
    fn no_l3_cache_data_returns_an_empty_mask() {
        assert_eq!(largest_cache_mask(&[], u64::MAX, false), 0);
    }

    #[test]
    fn set_thread_affinity_mask_drops_console_masks_in_fast_ccd_and_free() {
        let slot_a = 0u8;
        let slot_b = 1u8;
        let thread_a = (&raw const slot_a).cast_mut().cast::<c_void>();
        let thread_b = (&raw const slot_b).cast_mut().cast::<c_void>();

        for mode in [Mode::Fast, Mode::Ccd, Mode::Free] {
            for mask in [1 << 4, 0x1f00, 0xffff] {
                let action = place_affinity_mask(mode, mask, |_| {
                    unreachable!("only Title translates console masks")
                });
                assert_eq!(action, Placed::Dropped, "{mode:?} mask {mask:#x}");

                for (thread, live_mask) in [(thread_a, 0x303c03), (thread_b, 0x00ff_ffff)] {
                    let mut noted = None;
                    let returned = apply_affinity_mask(
                        thread,
                        mask,
                        action,
                        |_, _| panic!("must not pass mask through in {mode:?}"),
                        |t| {
                            assert_eq!(t, thread);
                            live_mask
                        },
                        |asked, host, done| noted = Some((asked, host, done)),
                    );
                    assert_eq!(returned, live_mask, "{mode:?} must return thread's live mask");
                    assert_eq!(noted, Some((mask as u64, None, true)));
                }
            }
        }
    }

    #[test]
    fn set_thread_affinity_mask_passes_zero_through_in_every_mode() {
        let slot = 0u8;
        let thread = (&raw const slot).cast_mut().cast::<c_void>();

        for mode in [Mode::Fast, Mode::Ccd, Mode::Title, Mode::Free] {
            let action = place_affinity_mask(mode, 0, |_| {
                unreachable!("mask == 0 must pass through without consulting cores")
            });
            assert_eq!(action, Placed::AsItIs, "{mode:?}");

            let mut forwarded = None;
            let returned = apply_affinity_mask(
                thread,
                0,
                action,
                |t, m| {
                    forwarded = Some((t, m));
                    0
                },
                |_| panic!("mask == 0 must not fall back to current_thread_mask"),
                |_, _, _| panic!("mask == 0 must not log via said"),
            );
            assert_eq!(forwarded, Some((thread, 0)), "{mode:?}");
            assert_eq!(returned, 0, "{mode:?}");
        }
    }

    #[test]
    fn set_thread_group_affinity_passes_zero_through_in_every_mode() {
        for mode in [Mode::Fast, Mode::Ccd, Mode::Title, Mode::Free] {
            assert_eq!(
                place_group_affinity_mask(mode, 0, 0, 1),
                Some(Placed::AsItIs),
                "{mode:?}",
            );
        }
    }

    #[test]
    fn set_thread_group_affinity_rejects_unsupported_title_groups() {
        assert_eq!(place_group_affinity_mask(Mode::Title, 1, 1, 2), None);
        assert_eq!(
            place_group_affinity_mask(Mode::Fast, 0, 1, 1),
            Some(Placed::Dropped),
        );
        assert_eq!(
            place_group_affinity_mask(Mode::Fast, 1, 1, 2),
            Some(Placed::Dropped),
        );
        assert_eq!(place_group_affinity_mask(Mode::Fast, 1, 1, 1), None);
        for mode in [Mode::Ccd, Mode::Free] {
            assert_eq!(place_group_affinity_mask(mode, 2, 1, 2), None);
        }
    }

    #[test]
    fn translated_group_affinity_uses_host_group_zero_and_clears_reserved() {
        let host = host_group_affinity(0x30);
        assert_eq!(host.mask, 0x30);
        assert_eq!(host.group, 0);
        assert_eq!(host.reserved, [0; 3]);
    }

    #[test]
    fn set_thread_affinity_mask_translates_drops_or_passes_through_in_title_mode() {
        let slot = 0u8;
        let thread = (&raw const slot).cast_mut().cast::<c_void>();

        let translated = place_affinity_mask(Mode::Title, 1 << 2, |asked| {
            assert_eq!(asked, 1 << 2);
            Placed::Host(0x30)
        });
        assert_eq!(translated, Placed::Host(0x30));
        for (host_prev, expected_accepted) in [(0xffffusize, true), (0usize, false)] {
            let mut forwarded = None;
            let mut noted = None;
            let returned = apply_affinity_mask(
                thread,
                1 << 2,
                translated,
                |t, m| {
                    forwarded = Some((t, m));
                    host_prev
                },
                |_| panic!("Host translation must not query current_thread_mask"),
                |asked, host, done| noted = Some((asked, host, done)),
            );
            assert_eq!(forwarded, Some((thread, 0x30)));
            assert_eq!(noted, Some((1 << 2, Some(0x30), expected_accepted)));
            assert_eq!(returned, host_prev);
        }

        let dropped = place_affinity_mask(Mode::Title, 1 << 2, |_| Placed::Dropped);
        assert_eq!(dropped, Placed::Dropped);
        let mut noted = None;
        let returned = apply_affinity_mask(
            thread,
            1 << 2,
            dropped,
            |_, _| panic!("Dropped must not call host SetThreadAffinityMask"),
            |t| {
                assert_eq!(t, thread);
                0x0fff
            },
            |asked, host, done| noted = Some((asked, host, done)),
        );
        assert_eq!(noted, Some((1 << 2, None, true)));
        assert_eq!(returned, 0x0fff);

        let all_host = 1usize << CONSOLE_PROCESSORS;
        let as_it_is = place_affinity_mask(Mode::Title, all_host, placed);
        assert_eq!(as_it_is, Placed::AsItIs);
        let mut forwarded = None;
        let returned = apply_affinity_mask(
            thread,
            all_host,
            as_it_is,
            |t, m| {
                forwarded = Some((t, m));
                0xffff
            },
            |_| panic!("AsItIs must not query current_thread_mask"),
            |_, _, _| panic!("AsItIs must not log via said"),
        );
        assert_eq!(forwarded, Some((thread, all_host)));
        assert_eq!(returned, 0xffff);
    }

    #[test]
    fn current_thread_mask_reports_live_non_zero_affinity_and_rejects_null() {
        assert_ne!(current_thread_mask(current_thread()), 0);
        assert_eq!(current_thread_mask(std::ptr::null_mut()), 0);
    }

    struct WarnLines(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

    impl tracing::Subscriber for WarnLines {
        fn register_callsite(
            &self,
            metadata: &'static tracing::Metadata<'static>,
        ) -> tracing::subscriber::Interest {
            if *metadata.level() <= tracing::Level::WARN {
                tracing::subscriber::Interest::sometimes()
            } else {
                tracing::subscriber::Interest::never()
            }
        }

        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            if *event.metadata().level() != tracing::Level::WARN {
                return;
            }
            struct Text(String);
            impl tracing::field::Visit for Text {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if !self.0.is_empty() {
                        self.0.push(' ');
                    }
                    self.0.push_str(&format!("{}={value:?}", field.name()));
                }
            }
            let mut text = Text(String::new());
            event.record(&mut text);
            self.0
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(text.0);
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    fn capture_warns<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
        let lines = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let got = tracing::subscriber::with_default(WarnLines(lines.clone()), f);
        let lines = lines.lock().unwrap_or_else(|e| e.into_inner()).clone();
        (got, lines)
    }

    #[test]
    fn denormals_switch_defaults_to_keep_allows_flush_and_warns_on_unknown() {
        for (raw, expected) in [
            (None, false),
            (Some(""), false),
            (Some("  "), false),
            (Some("keep"), false),
            (Some(" KEEP "), false),
            (Some("flush"), true),
            (Some(" FLUSH "), true),
        ] {
            let (got, warns) = capture_warns(|| super::parse_denormals(raw.map(OsStr::new)));
            assert_eq!(got, expected, "{raw:?}");
            assert!(warns.is_empty(), "{raw:?} unexpectedly warned: {warns:?}");
        }

        for (bad, needle) in [("invalid", "invalid"), ("1", "1"), ("\"flush\"", "flush")] {
            let (got, warns) = capture_warns(|| super::parse_denormals(Some(OsStr::new(bad))));
            assert!(!got, "{bad:?} must keep default false");
            assert_eq!(warns.len(), 1, "{bad:?} warns: {warns:?}");
            assert!(warns[0].contains("LARP_DENORMALS"), "{bad:?}: {warns:?}");
            assert!(warns[0].contains("none of flush, keep"), "{bad:?}: {warns:?}");
            assert!(warns[0].contains(needle), "{bad:?}: {warns:?}");
        }

        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let value = OsStr::from_bytes(b"flus\xffh");
            let (got, warns) = capture_warns(|| super::parse_denormals(Some(value)));
            assert!(!got);
            assert_eq!(warns.len(), 1, "{warns:?}");
            assert!(warns[0].contains("LARP_DENORMALS"), "{warns:?}");
        }

        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            let value = std::ffi::OsString::from_wide(&[0x66, 0x6c, 0xD800]);
            let (got, warns) = capture_warns(|| super::parse_denormals(Some(&value)));
            assert!(!got);
            assert_eq!(warns.len(), 1, "{warns:?}");
            assert!(warns[0].contains("LARP_DENORMALS"), "{warns:?}");
        }
    }
}

#[cfg(all(test, target_arch = "x86_64"))]
mod ftz_daz_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    const EXPECTED_FTZ_DAZ: u32 = 0x8040;

    fn mxcsr() -> u32 {
        let mut csr = 0u32;
        // SAFETY: reads this thread's SSE control word.
        unsafe { std::arch::asm!("stmxcsr [{}]", in(reg) &raw mut csr, options(nostack)) };
        csr
    }

    fn set_mxcsr(csr: u32) {
        // SAFETY: writes this thread's SSE control word with a caller-supplied value.
        unsafe { std::arch::asm!("ldmxcsr [{}]", in(reg) &raw const csr, options(nostack)) };
    }

    struct ThreadHandle(*mut c_void);

    impl Drop for ThreadHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                let close = host!("kernel32.dll", "CloseHandle": extern "system" fn(*mut c_void) -> i32);
                // SAFETY: `self.0` is an owned Win32 handle returned by `CreateThread`.
                let _ = close(self.0);
            }
        }
    }

    extern "system" fn report(out: *mut c_void) -> u32 {
        // SAFETY: creator passed one `Arc<[AtomicU32; 2]>` via `Arc::into_raw`.
        let slot = unsafe { Arc::from_raw(out.cast::<[AtomicU32; 2]>()) };
        let tiny = std::hint::black_box(f32::from_bits(1));
        slot[0].store(mxcsr(), Ordering::Release);
        slot[1].store(
            (tiny * std::hint::black_box(1.0f32)).to_bits(),
            Ordering::Release,
        );
        7
    }

    fn assert_report_start(thread: &ThreadHandle) {
        const THREAD_QUERY_SET_WIN32_START_ADDRESS: u32 = 9;
        let query = host!(
            "ntdll.dll",
            "NtQueryInformationThread": extern "system" fn(*mut c_void, u32, *mut usize, u32, *mut u32) -> i32
        );
        let mut win32_start = 0usize;
        let status = query(
            thread.0,
            THREAD_QUERY_SET_WIN32_START_ADDRESS,
            &raw mut win32_start,
            size_of::<usize>() as u32,
            std::ptr::null_mut(),
        );
        assert_eq!(status, 0);
        assert_eq!(win32_start, report as *const () as usize);
    }

    fn run_created_thread_probe() -> (u32, u32) {
        let wait = host!("kernel32.dll", "WaitForSingleObject": extern "system" fn(*mut c_void, u32) -> u32);
        let resume = host!("kernel32.dll", "ResumeThread": extern "system" fn(*mut c_void) -> u32);
        let code = host!("kernel32.dll", "GetExitCodeThread": extern "system" fn(*mut c_void, *mut u32) -> i32);

        let seen = Arc::new([AtomicU32::new(0), AtomicU32::new(u32::MAX)]);
        let raw = Arc::into_raw(Arc::clone(&seen));
        let raw_thread = CreateThread(
            std::ptr::null(),
            0,
            report as *const c_void,
            raw.cast_mut().cast(),
            CREATE_SUSPENDED,
            std::ptr::null_mut(),
        );
        if raw_thread.is_null() {
            // SAFETY: thread was never created so the thread-owned `Arc` clone must be reclaimed here.
            unsafe { drop(Arc::from_raw(raw)) };
            panic!("CreateThread returned null");
        }
        let thread = ThreadHandle(raw_thread);

        // Wine publishes the start address in the new thread's init_thread
        // request. CreateThread can return before that, so query the still-open
        // handle after the wait on Wine. Windows exposes it while suspended.
        let wine = larp_core::wine::on_wine();
        if !wine {
            assert_report_start(&thread);
        }
        assert_eq!(resume(thread.0), 1, "expected one suspension");
        assert_eq!(wait(thread.0, 10_000), 0);
        if wine {
            assert_report_start(&thread);
        }
        let mut exit = 0;
        assert!(code(thread.0, &mut exit) != 0);
        assert_eq!(exit, 7);
        (seen[0].load(Ordering::Acquire), seen[1].load(Ordering::Acquire))
    }

    #[test]
    #[ignore = "spawned in isolated child processes by title_threads_flush_and_keep_denormals_in_isolated_processes"]
    fn title_threads_flush_denormals_probe() {
        set_mxcsr(mxcsr() & !EXPECTED_FTZ_DAZ);
        assert_eq!(mxcsr() & EXPECTED_FTZ_DAZ, 0);

        let (seen_csr, seen_denormal) = run_created_thread_probe();
        assert_eq!(seen_csr & EXPECTED_FTZ_DAZ, EXPECTED_FTZ_DAZ, "mxcsr {seen_csr:#x}");
        assert_eq!(seen_denormal, 0, "denormal was not flushed on created thread");
        let (rust_csr, rust_denormal) = run_rust_thread_probe();
        assert_eq!(rust_csr & EXPECTED_FTZ_DAZ, EXPECTED_FTZ_DAZ, "Rust worker mxcsr {rust_csr:#x}");
        assert_eq!(rust_denormal, 0, "denormal was not flushed on Rust-owned worker");

        apply_thread_denormal_mode();
        assert_eq!(mxcsr() & EXPECTED_FTZ_DAZ, EXPECTED_FTZ_DAZ);
    }

    #[test]
    #[ignore = "spawned in isolated child processes by title_threads_flush_and_keep_denormals_in_isolated_processes"]
    fn title_threads_keep_denormals_probe() {
        set_mxcsr(mxcsr() & !EXPECTED_FTZ_DAZ);
        assert_eq!(mxcsr() & EXPECTED_FTZ_DAZ, 0);

        apply_thread_denormal_mode();
        assert_eq!(mxcsr() & EXPECTED_FTZ_DAZ, 0, "keep mode altered calling thread MXCSR");

        let (seen_csr, seen_denormal) = run_created_thread_probe();
        assert_eq!(seen_csr & EXPECTED_FTZ_DAZ, 0, "keep mode altered created thread MXCSR {seen_csr:#x}");
        assert_eq!(seen_denormal, 1, "keep mode unexpectedly flushed subnormal");
        let (rust_csr, rust_denormal) = run_rust_thread_probe();
        assert_eq!(rust_csr & EXPECTED_FTZ_DAZ, 0, "keep mode altered Rust worker MXCSR {rust_csr:#x}");
        assert_eq!(rust_denormal, 1, "keep mode unexpectedly flushed Rust worker subnormal");
    }

    fn assert_probe_passed(mode: &str, out: &std::process::Output) {
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("test result: ok. 1 passed;"),
            "{mode} probe failed: status={:?}\nstdout:\n{stdout}\nstderr:\n{}",
            out.status,
            String::from_utf8_lossy(&out.stderr),
        );
    }

    fn run_rust_thread_probe() -> (u32, u32) {
        std::thread::spawn(|| {
            set_mxcsr(mxcsr() & !EXPECTED_FTZ_DAZ);
            apply_thread_denormal_mode();
            let tiny = std::hint::black_box(f32::from_bits(1));
            (
                mxcsr(),
                (tiny * std::hint::black_box(1.0f32)).to_bits(),
            )
        })
        .join()
        .expect("Rust-owned worker probe")
    }

    #[test]
    fn title_threads_flush_and_keep_denormals_in_isolated_processes() {
        let exe = std::env::current_exe().expect("current test executable");

        let default_out = std::process::Command::new(&exe)
            .env_remove("LARP_DENORMALS")
            .args([
                "--exact",
                "modules::placement::ftz_daz_tests::title_threads_keep_denormals_probe",
                "--ignored",
                "--nocapture",
            ])
            .output()
            .expect("spawn default keep denormals probe");
        assert_probe_passed("default keep", &default_out);

        let keep_out = std::process::Command::new(&exe)
            .env("LARP_DENORMALS", "keep")
            .args([
                "--exact",
                "modules::placement::ftz_daz_tests::title_threads_keep_denormals_probe",
                "--ignored",
                "--nocapture",
            ])
            .output()
            .expect("spawn explicit keep denormals probe");
        assert_probe_passed("explicit keep", &keep_out);

        let flush_out = std::process::Command::new(&exe)
            .env("LARP_DENORMALS", "flush")
            .args([
                "--exact",
                "modules::placement::ftz_daz_tests::title_threads_flush_denormals_probe",
                "--ignored",
                "--nocapture",
            ])
            .output()
            .expect("spawn flush denormals probe");
        assert_probe_passed("flush", &flush_out);
    }
}
