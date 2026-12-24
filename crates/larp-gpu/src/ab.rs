//! Measuring a change while the title runs: switches that flip back and
//! forth in one run, so that both sides are measured in the same scene.
//!
//! `LARP_AB=<seconds>,<FLAG>[,<FLAG>..]` (the names of on/off flags read
//! through [`crate::perf_flags::env_bool`] that can be flipped, see
//! [`FLIPPABLE`]). The next phase begins at the first present `<seconds>`
//! after the present that began this one, so a stall that outlasts a phase
//! delays the next one and never skips it. The phase's Gray-code
//! bits select the flags: within each cycle, adjacent phases change one flag
//! at a time. Every other cycle traverses the same sequence in reverse,
//! repeating the boundary setting so each flag is first-on in half of its
//! pairs and first-off in the other half. Drift over the run (heat, clocks,
//! caches warming up) therefore cannot follow one state. Each phase's frame
//! times are logged at its end
//! (the frames of its first second left out), with the draws a frame and
//! the process's CPU time a frame. A flag named here does not go by its own
//! variable any more.
//!
//! Why: two runs of a title on a PC differ by 30 % or more in what they
//! draw and where they stand, so a change that is worth a few percent
//! cannot be told from one run to the next. Phases a few seconds apart in
//! one scene can: `tools/ab/ab.py` pairs each phase with the phase of the
//! same cycle that differs by one flag only, and gives the median gain with a
//! sign test and a 95 % interval. Each logged phase names its run and the
//! flags in bit order, so phases of two runs in one log are refused.
//!
//! A flag flips at a present, while the title's other threads go on, so only
//! a flag whose every read is a free choice between two paths that are both
//! right can be named: [`FLIPPABLE`] lists them. `LARP_OPT_COPY_BATCH` is
//! read twice in one submission (`pieces_send` is skipped at one read and
//! `small_and_heap_send` takes it over at the other), and
//! `LARP_OPT_LIST_REUSE` and `LARP_OPT_VIEW_MIRROR` keep what they decided
//! in a structure (`dirty`, `has_away`, `strides_held`): a flip between two
//! reads could skip or repeat an upload for a frame, so they are refused
//! until each is read once per operation.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// The flags that can be flipped while the title runs: `LARP_FAST_HEAP_TABLES`
/// only probes a cache (off, the probe is skipped), and each read of
/// `LARP_OPT_RELEASE_HELD` picks between two ways to release that are both
/// right at that moment (a recheck a caller left to the pass holding
/// `RELEASING` is honoured whatever the flag reads by then, so a flip cannot
/// lose it).
const FLIPPABLE: [&str; 2] = ["LARP_FAST_HEAP_TABLES", "LARP_OPT_RELEASE_HELD"];

struct Asked {
    seconds: f64,
    switches: Vec<String>,
}

/// Longest phase taken, in seconds: past it a run would never flip.
const SECONDS_MOST: f64 = 3600.0;

fn parse(text: &str) -> Option<Asked> {
    let mut parts = text.split(',').map(str::trim);
    // `inf` and `NaN` parse as numbers; a finite value is needed, or the phase
    // number would stay 0 and nothing would ever flip.
    let seconds = parts
        .next()?
        .parse::<f64>()
        .ok()
        .filter(|s| s.is_finite() && *s > 1.0 && *s <= SECONDS_MOST)?;
    let switches: Vec<String> = parts
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    // A name twice would be one bit read by `pick` (the first) and one never
    // read, so the phases would repeat for nothing: refused.
    let distinct = switches
        .iter()
        .enumerate()
        .all(|(at, s)| !switches[..at].contains(s));
    (!switches.is_empty() && distinct && switches.iter().all(|s| FLIPPABLE.contains(&s.as_str())))
        .then_some(Asked { seconds, switches })
}

fn asked() -> Option<&'static Asked> {
    #[cfg(test)]
    ASKS.with(|n| n.set(n.get() + 1));
    static ASKED: OnceLock<Option<Asked>> = OnceLock::new();
    ASKED
        .get_or_init(|| {
            let text = std::env::var("LARP_AB").ok()?;
            let asked = parse(&text);
            if asked.is_none() {
                tracing::warn!(
                    "LARP_AB={text:?} ignored: it is <seconds above 1, up to 3600>,<flag>[,<flag>] with flags among {FLIPPABLE:?}, each named once"
                );
            }
            asked
        })
        .as_ref()
}

#[cfg(test)]
thread_local! {
    /// How many times [`asked`] ran on this thread, for the tests.
    static ASKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Whether `LARP_AB` asked for phases: decided once by [`init`], before the
/// first present, so that a present with it unset costs one relaxed load.
static AB_ON: AtomicBool = AtomicBool::new(false);

/// Reads `LARP_AB` once, at startup before any present, and starts the
/// thread that sums up the phases ([`reporter`]). Without that thread the
/// experiment stays off: a phase is never summed up on the present thread.
pub(crate) fn init() {
    AB_ON.store(ab_on(asked(), |a| reporter(a).is_some()), Relaxed);
}

/// Whether the phases run: `LARP_AB` asked for them and their reporter
/// thread started. A reporter that cannot start is logged once.
fn ab_on<A>(asked: Option<A>, start_reporter: impl FnOnce(A) -> bool) -> bool {
    let Some(asked) = asked else { return false };
    let started = start_reporter(asked);
    if !started {
        tracing::warn!("A/B test: no thread to sum up the phases (LARP_AB): the test is off");
    }
    started
}

/// The switches that are on now, a bit each.
static BITS: AtomicU32 = AtomicU32::new(0);

/// Whether `switch` is on now, if it is one of those that flip. With the
/// test off (`LARP_AB` unset, or its reporter did not start) every flag
/// keeps its own variable, and `LARP_AB`'s `OnceLock` is not read.
fn pick_from(switch: &str, asked: &Asked, bits: u32) -> Option<bool> {
    let bit = asked.switches.iter().position(|s| s == switch)?;
    Some(bits >> bit & 1 != 0)
}

#[inline]
pub(crate) fn pick(switch: &str) -> Option<bool> {
    if !AB_ON.load(Relaxed) {
        return None;
    }
    pick_from(switch, asked()?, BITS.load(Relaxed))
}

/// What the run has seen of the phase under way.
struct Phase {
    number: u64,
    began: std::time::Instant,
    last: std::time::Instant,
    drawn: u64,
    frames: Vec<f32>,
    draws: u64,
    /// The process's CPU time (ms) and the time, when the first counted frame
    /// of the phase ended.
    cpu_from: Option<(f64, std::time::Instant)>,
}

/// The process's CPU time so far, user and kernel, all threads, in
/// milliseconds.
fn process_cpu_ms() -> f64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: out parameters of a query on the current process.
    if unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    } == 0
    {
        return 0.0;
    }
    let ms = |t: FILETIME| {
        ((u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)) as f64 / 1e4
    };
    ms(kernel) + ms(user)
}

#[cfg(test)]
thread_local! {
    /// How many times [`summary`] ran on this thread, for the tests.
    static SUMMARIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The frames' mean, median and ninth decile.
fn summary(frames: &mut [f32]) -> (f32, f32, f32) {
    #[cfg(test)]
    SUMMARIES.with(|n| n.set(n.get() + 1));
    if frames.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let mean = frames.iter().sum::<f32>() / frames.len() as f32;
    frames.sort_by(f32::total_cmp);
    (
        mean,
        frames[frames.len() / 2],
        frames[frames.len() * 9 / 10],
    )
}

/// A phase that has just ended, as read at the present that ended it: all
/// the sorting and reporting is left to [`report`],
/// on another thread; the next phase's first second is excluded from measurement
/// to let it finish before CPU sampling begins.
struct Ended {
    number: u64,
    was: u32,
    frames: Vec<f32>,
    draws: u64,
    /// The process's CPU time (ms) used from the end of the first counted
    /// frame to the end of the phase, and the time that took, if the phase
    /// counted more than one frame.
    cpu_used: Option<(f64, std::time::Duration)>,
    next_after: u64,
}

/// Counts the frame that ended at `now` in the phase under way and, when
/// the phase's time is over, begins the next and gives back the one that
/// ended. `cpu` (the process's CPU time) is read at the first counted frame
/// and, at the end of a phase, before anything else is done; the frames are
/// moved out, never sorted here.
fn step(
    p: &mut Phase,
    seconds: f64,
    switches: usize,
    now: std::time::Instant,
    drawn: u64,
    mut cpu: impl FnMut() -> f64,
    next_after: impl FnOnce() -> u64,
) -> Option<Ended> {
    // A frame belongs to the measured window only when its whole interval
    // starts after warmup, not merely when its ending present does.
    if p.last.duration_since(p.began) >= std::time::Duration::from_secs(1) {
        p.frames.push((now - p.last).as_secs_f32() * 1000.0);
        p.draws += drawn.saturating_sub(p.drawn);
        if p.cpu_from.is_none() {
            p.cpu_from = Some((cpu(), now));
        }
    }
    (p.last, p.drawn) = (now, drawn);
    // One phase at a time from the boundary that was actually reached: after
    // a stall, the next phase still changes one flag.
    if (now - p.began).as_secs_f64() < seconds {
        return None;
    }
    let number = p.number + 1;
    // The CPU reading comes first, so nothing done at the boundary is in it.
    let cpu_used = match p.cpu_from {
        Some((from, at)) if p.frames.len() > 1 => Some((cpu() - from, now - at)),
        _ => None,
    };
    let bits = |number: u64| phase_bits(number, switches);
    let was = bits(p.number);
    BITS.store(bits(number), Relaxed);
    // A move: the next phase gets a vector as large, whose pages are only
    // touched as its frames come.
    let room = p.frames.len();
    let frames = std::mem::replace(&mut p.frames, Vec::with_capacity(room));
    let ended = Ended {
        number: p.number,
        was,
        frames,
        draws: p.draws,
        cpu_used,
        next_after: next_after(),
    };
    (p.number, p.began, p.draws, p.cpu_from) = (number, now, 0, None);
    Some(ended)
}

/// The switches on in phase `number`: Gray-code order within a cycle, reversed
/// every other cycle to balance which side of each pair runs first.
fn phase_bits(number: u64, switches: usize) -> u32 {
    let all = (1u64 << switches) - 1;
    let at = number & all;
    let step = if number >> switches & 1 == 0 {
        at
    } else {
        all ^ at
    };
    (step ^ (step >> 1)) as u32
}

fn format_report_line(
    run: u64,
    switches: &[String],
    phase: u64,
    bits: u32,
    on: &[&str],
    frames: usize,
    mean: f64,
    median: f64,
    p90: f64,
    draws_per_frame: f64,
    cpu_frame: f64,
    cores: f64,
    next_after: u64,
) -> String {
    format!(
        "A/B test: run {run} flags [{}] phase {phase} bits {bits} on [{}]: {frames} frames, mean {mean:.3} ms, median {median:.3}, p90 {p90:.3}, {draws_per_frame:.0} draws a frame, cpu {cpu_frame:.3} ms a frame ({cores:.2} cores of the process); the next begins after frame {next_after}",
        switches.join(" "),
        on.join(" ")
    )
}

/// Sums up a phase that ended and logs it; off the present thread. `run`
/// tells this process's phases from another run's in the same log.
fn report(switches: &[String], run: u64, mut e: Ended) {
    let (mean, median, most) = summary(&mut e.frames);
    // The CPU a frame (the frames counted after the first one) and as cores.
    let (cpu_frame, cores) = match e.cpu_used {
        Some((used, took)) => (
            used / (e.frames.len() - 1) as f64,
            used / (took.as_secs_f64() * 1000.0).max(1.0),
        ),
        None => (0.0, 0.0),
    };
    let on: Vec<&str> = switches
        .iter()
        .enumerate()
        .filter(|(n, _)| e.was >> n & 1 != 0)
        .map(|(_, s)| s.as_str())
        .collect();
    let line = format_report_line(
        run,
        switches,
        e.number,
        e.was,
        &on,
        e.frames.len(),
        mean.into(),
        median.into(),
        most.into(),
        e.draws as f64 / e.frames.len().max(1) as f64,
        cpu_frame,
        cores,
        e.next_after,
    );
    tracing::info!("{line}");
}

/// The thread that sums up the phases that end, started by [`init`] before
/// the first present, so no present waits for it.
fn reporter(asked: &'static Asked) -> &'static Option<std::sync::mpsc::Sender<Ended>> {
    static TO: OnceLock<Option<std::sync::mpsc::Sender<Ended>>> = OnceLock::new();
    TO.get_or_init(|| {
        let (to, from) = std::sync::mpsc::channel::<Ended>();
        // The run: the time this process started its phases, in ms since 1970.
        let run = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        std::thread::Builder::new()
            .name("larp-ab-report".into())
            .spawn(move || from.into_iter().for_each(|e| report(&asked.switches, run, e)))
            .ok()
            .map(|_| to)
    })
}

/// The title's present ends on this thread: counts the frame in the phase
/// under way, and begins the next phase when its time has come. The old
/// frame buffer is moved and a new one reserved; sorting is done on
/// [`reporter`]'s thread. With `LARP_AB` unset this is one relaxed load:
/// no `OnceLock`, lock or clock is touched.
#[inline]
pub(crate) fn presented() {
    if AB_ON.load(Relaxed) {
        phases();
    }
}

#[cold]
fn phases() {
    let Some(asked) = asked() else {
        return;
    };
    static PHASE: Mutex<Option<Phase>> = Mutex::new(None);
    let ended = {
        let mut phase = PHASE.lock().unwrap_or_else(|e| e.into_inner());
        // Read under the lock: two presents that overlap still give `step`
        // times in order, so its `Instant` subtractions cannot go negative.
        let now = std::time::Instant::now();
        let drawn = crate::draw::drawn();
        let p = phase.get_or_insert_with(|| Phase {
            number: 0,
            began: now,
            last: now,
            drawn,
            frames: Vec::new(),
            draws: 0,
            cpu_from: None,
        });
        step(
            p,
            asked.seconds,
            asked.switches.len(),
            now,
            drawn,
            process_cpu_ms,
            crate::queue::presented,
        )
    };
    // [`init`] turned the test on only with the reporter running; the
    // thread only ends with the process.
    if let Some(e) = ended
        && let Some(to) = reporter(asked)
    {
        let _ = to.send(e);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn report_line_matches_the_python_parser_fixture() {
        let line = format_report_line(
            1,
            &FLIPPABLE.map(String::from),
            2,
            2,
            &["LARP_OPT_RELEASE_HELD"],
            600,
            8.0,
            8.0,
            8.0,
            1000.0,
            4.0,
            0.5,
            1200,
        );
        assert_eq!(
            line,
            include_str!("../../../tools/ab/test_ab_report_line.txt").trim()
        );
    }

    use super::*;

    #[test]
    fn flags_and_seconds_are_read_and_frames_summed_up() {
        let a = parse("10, LARP_FAST_HEAP_TABLES,LARP_OPT_RELEASE_HELD").unwrap();
        assert_eq!(
            (a.seconds, a.switches),
            (
                10.0,
                vec![
                    "LARP_FAST_HEAP_TABLES".to_string(),
                    "LARP_OPT_RELEASE_HELD".to_string()
                ]
            )
        );
        assert!(parse("10").is_none());
        assert!(parse("x,LARP_FAST_HEAP_TABLES").is_none());
        assert!(parse("0,LARP_FAST_HEAP_TABLES").is_none());
        assert!(parse("1,LARP_FAST_HEAP_TABLES").is_none());
        // `inf`, `NaN` and a phase too long to ever end parse as f64 but would
        // never flip; a flag named twice would leave a bit unread.
        assert!(parse("inf,LARP_FAST_HEAP_TABLES").is_none());
        assert!(parse("NaN,LARP_FAST_HEAP_TABLES").is_none());
        assert!(parse("1e300,LARP_FAST_HEAP_TABLES").is_none());
        assert!(parse("3601,LARP_FAST_HEAP_TABLES").is_none());
        assert!(parse("3600,LARP_FAST_HEAP_TABLES").is_some());
        assert!(parse("6,LARP_FAST_HEAP_TABLES,LARP_FAST_HEAP_TABLES").is_none());
        assert!(
            parse("6,LARP_FAST_HEAP_TABLES,LARP_OPT_RELEASE_HELD,LARP_FAST_HEAP_TABLES").is_none()
        );
        // Read twice in one submission, or held in a structure: refused.
        assert!(parse("6,LARP_OPT_COPY_BATCH").is_none());
        assert!(parse("6,LARP_FAST_HEAP_TABLES,LARP_OPT_LIST_REUSE").is_none());
        assert_eq!(summary(&mut [30.0, 10.0, 20.0]), (20.0, 20.0, 30.0));
        assert_eq!(summary(&mut []), (0.0, 0.0, 0.0));
        assert_eq!(pick("LARP_NONE_SUCH"), None);
    }

    #[test]
    fn each_flippable_reads_its_own_bit() {
        let asked = Asked {
            seconds: 6.0,
            switches: FLIPPABLE.iter().map(|name| (*name).to_string()).collect(),
        };
        for (bits, fast, release) in [
            (0, false, false),
            (1, true, false),
            (2, false, true),
            (3, true, true),
        ] {
            assert_eq!(pick_from(FLIPPABLE[0], &asked, bits), Some(fast));
            assert_eq!(pick_from(FLIPPABLE[1], &asked, bits), Some(release));
        }
        assert_eq!(pick_from("LARP_NOT_FLIPPABLE", &asked, 3), None);
    }

    fn phase(at: std::time::Instant) -> Phase {
        Phase {
            number: 0,
            began: at,
            last: at,
            drawn: 0,
            frames: Vec::new(),
            draws: 0,
            cpu_from: None,
        }
    }

    #[test]
    fn frame_that_straddles_warmup_is_not_counted() {
        use std::time::Duration;
        let start = std::time::Instant::now();
        let mut p = phase(start);
        for (frame, elapsed) in [900, 1100, 1200, 2100].into_iter().enumerate() {
            let at = start + Duration::from_millis(elapsed);
            let ended = step(&mut p, 2.0, 1, at, frame as u64, || 0.0, || 0);
            if elapsed == 2100 {
                let ended = ended.expect("phase ended");
                assert_eq!(ended.frames, vec![100.0, 900.0]);
                assert_eq!(ended.draws, 2);
            } else {
                assert!(ended.is_none());
            }
        }
    }

    /// The longest phase at 60 frames a second: 216 000 frames. Its end
    /// moves them out and sorts nothing on the present thread.
    #[test]
    fn a_phase_of_an_hour_ends_with_a_move_not_a_sort() {
        use std::time::Duration;
        let start = std::time::Instant::now();
        let mut p = phase(start);
        let (mut at, mut drawn, mut n) = (start, 0u64, 0u64);
        let before = SUMMARIES.with(std::cell::Cell::get);
        let ended = loop {
            // 15 and 18.333 ms in turn: 60 a second, never in order.
            n += 1;
            at += Duration::from_micros(if n % 2 == 0 { 15_000 } else { 18_333 });
            drawn += 10;
            let boundary = at.duration_since(start).as_secs_f64() >= 3600.0;
            let timed = std::time::Instant::now();
            let ended = step(&mut p, 3600.0, 1, at, drawn, || 0.0, || n);
            if boundary {
                // Generous: a move and an allocation, where a sort of
                // 216 000 frames takes far longer in a debug build.
                assert!(timed.elapsed() < Duration::from_millis(50));
            }
            if let Some(e) = ended {
                break e;
            }
            assert!(n < 300_000);
        };
        assert_eq!(SUMMARIES.with(std::cell::Cell::get), before);
        assert!(ended.frames.len() > 215_000, "{}", ended.frames.len());
        // In the order they came: not sorted.
        assert!(ended.frames.windows(2).any(|w| w[0] > w[1]));
        assert!(p.frames.is_empty() && p.frames.capacity() >= ended.frames.len());
        assert_eq!((ended.number, p.number, ended.next_after), (0, 1, n));
    }

    /// The process's CPU time at the end of a phase is read before any
    /// summing up, and the summing up is all in `report`.
    #[test]
    fn cpu_is_read_before_the_phase_is_summed_up() {
        use std::time::Duration;
        let start = std::time::Instant::now();
        let mut p = phase(start);
        let before = SUMMARIES.with(std::cell::Cell::get);
        let mut reads = Vec::new();
        let mut ended = None;
        for n in 1..=200u64 {
            let at = start + Duration::from_millis(16 * n);
            ended = step(
                &mut p,
                2.0,
                2,
                at,
                n,
                || {
                    reads.push(SUMMARIES.with(std::cell::Cell::get));
                    100.0 * reads.len() as f64
                },
                || n,
            );
            if ended.is_some() {
                break;
            }
        }
        let e = ended.unwrap();
        // Read at the first counted frame and at the end, no summary before.
        assert_eq!(reads, vec![before, before]);
        let (used, took) = e.cpu_used.unwrap();
        assert_eq!(used, 100.0);
        assert!(took > Duration::ZERO);
        assert_eq!(SUMMARIES.with(std::cell::Cell::get), before);
        report(&["LARP_FAST_HEAP_TABLES".to_string()], 1, e);
        assert_eq!(SUMMARIES.with(std::cell::Cell::get), before + 1);
    }

    /// Off (nothing set `AB_ON`), a present does not read `LARP_AB`'s
    /// `OnceLock` at all.
    #[test]
    fn off_a_present_reads_no_once_lock() {
        assert!(!AB_ON.load(Relaxed));
        let before = ASKS.with(std::cell::Cell::get);
        for _ in 0..1000 {
            presented();
        }
        assert_eq!(ASKS.with(std::cell::Cell::get), before);
    }

    /// Off, a flag read goes by its own variable: `pick` gives nothing and
    /// does not read `LARP_AB`'s `OnceLock`.
    #[test]
    fn off_pick_leaves_flags_to_their_variables() {
        assert!(!AB_ON.load(Relaxed));
        let before = ASKS.with(std::cell::Cell::get);
        for flag in FLIPPABLE {
            assert_eq!(pick(flag), None);
        }
        assert_eq!(ASKS.with(std::cell::Cell::get), before);
    }

    /// Every combination once a cycle, the cycle reversed every other time.
    #[test]
    fn every_other_cycle_runs_in_reverse() {
        let bits: Vec<u32> = (0..8).map(|n| phase_bits(n, 2)).collect();
        assert_eq!(bits, [0, 1, 3, 2, 2, 3, 1, 0]);
        assert!(
            bits[..4]
                .windows(2)
                .all(|pair| (pair[0] ^ pair[1]).count_ones() == 1)
        );
        assert_eq!(bits[3], bits[4]);
        assert!(
            bits[4..]
                .windows(2)
                .all(|pair| (pair[0] ^ pair[1]).count_ones() == 1)
        );
        let one: Vec<u32> = (0..6).map(|n| phase_bits(n, 1)).collect();
        assert_eq!(one, [0, 1, 1, 0, 0, 1]);
        // Over two cycles each flag is on first in as many pairs as off first.
        // As `tools/ab/ab.py` pairs them: each phase with the phase of its own
        // cycle whose bits differ in that flag only, at whatever distance.
        for bit in 0..2 {
            let (mut on_first, mut off_first) = (0, 0);
            for n in 0..8usize {
                let cycle = n / 4 * 4;
                let partner = (cycle..cycle + 4).find(|&m| bits[m] == bits[n] ^ 1 << bit).unwrap();
                if n < partner {
                    if bits[n] >> bit & 1 == 1 {
                        on_first += 1
                    } else {
                        off_first += 1
                    }
                }
            }
            assert_eq!((on_first, off_first), (2, 2), "bit {bit}");
        }
    }

    /// A present that comes long after a phase's end begins the next phase,
    /// not the one the elapsed time would name: one flag changes, none is
    /// skipped.
    #[test]
    fn a_stall_past_a_phase_moves_on_one_phase() {
        use std::time::Duration;
        let start = std::time::Instant::now();
        let mut p = phase(start);
        // Two-second phases, two flags; no present from 0.1 s to 4.1 s.
        let mut numbers = Vec::new();
        for ms in [100u64, 4100, 4200, 6000, 6100, 8100] {
            let at = start + Duration::from_millis(ms);
            if let Some(e) = step(&mut p, 2.0, 2, at, ms, || 0.0, || 0) {
                numbers.push((ms, e.number, p.number));
                assert_eq!((e.was ^ phase_bits(p.number, 2)).count_ones(), 1, "at {ms} ms");
            }
        }
        // The stalled present ends phase 0 and begins phase 1, which lasts its
        // two seconds from there (to 6.1 s, not 6.0 s).
        assert_eq!(numbers, vec![(4100, 0, 1), (6100, 1, 2), (8100, 2, 3)]);
    }

    #[test]
    fn a_reporter_that_cannot_start_keeps_the_test_off() {
        assert!(!ab_on(Some(()), |()| false));
        assert!(ab_on(Some(()), |()| true));
        assert!(!ab_on(None::<()>, |()| unreachable!()));
    }
}
