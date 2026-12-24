//! The title's four compute queues share the [`COMPUTE`] host queue by default.
//! Set `LARP_ONE_QUEUE=1` to run their submissions on [`GRAPHICS`] in submission
//! order with graphics. The title orders its queues by its own fences.
//!
//! The copies into buffers in the card's memory that a title event says
//! are final and that no list still to run depends on as they were (the
//! fed graphics heap, buffer objects, taken buffers, the pieces' bytes)
//! go to the copy queue (`crate::host::Host::copy_send`, `pieces_send`);
//! every submission's
//! queue goes behind its fence, and neither host queue waits for the other
//! on their account. Everything else of the layer's own that goes to the
//! card ahead of a submission's lists (the readback objects' bytes,
//! textures, the sends to copies in the card's memory, the card copies
//! between host copies) goes to [`GRAPHICS`],
//! whichever queue the lists run on: those sends are numbered and ordered
//! on one queue (`crate::shadow`'s notes on the relay, `QUEUE_ORDER` in `crate::host`),
//! and the relay's fetch of card copies' pieces is ordered among them
//! there. A submission's lists run on its own host queue with their
//! preludes (the fills on the card), the copies behind them and the compare
//! of copies in the card's memory.
//!
//! The two queues are ordered against each other by host fence waits
//! (`ID3D12CommandQueue::Wait` on the other queue's fence, at a value
//! already signalled), each placed by `crate::host::Host::order`, only
//! where something asks ([`WHY_TITLE`] to [`WHY_HANDOFF`]), the same way
//! round for both queues where the reason is what both lists touch:
//! - a value wait of the title's that a flight's bottom-of-pipe write
//!   meets;
//! - a title list with a wait for earlier work: behind everything sent to
//!   the other queue before it;
//! - a texture or a range of a host copy both touch, one writing it, or
//!   what the layer's copies on the card, its compare or its fills read
//!   and the other writes, or two compares;
//! - a texture a submission does not write that the layer's copy of a
//!   texture read back takes to the copy layout and back: behind a flight
//!   of the other queue that names it and behind the newest flight that
//!   may read it through an untracked heap view (`crate::host` `untold`);
//! - the other way round, a flight of the other queue whose copy back
//!   takes a texture to the copy layout and back, which the submission
//!   does not name and may reach through a view picked from a heap: behind
//!   the whole flight, where the title's waits put the submission behind a
//!   mark inside it (the copy back follows the flight's marks) or the
//!   flight does not write the texture (`crate::host` `bracketed`). The
//!   layout changes the title's barriers state order nothing here: they
//!   stand where they stand on the console (`crate::barriers`), and the
//!   title orders them by its fences;
//! - the layer's sends to the graphics queue: one goes behind every
//!   compute flight the card may still run (what their shaders read
//!   through views picked from a heap is not tracked); compute lists go
//!   behind every send before them (the graphics queue's fence is
//!   signalled behind a submission's sends), so a compute submission with
//!   sends of its own goes behind everything sent to the graphics queue
//!   before it;
//! - the relay's fetch of card copies' pieces (on the graphics queue,
//!   behind every compute flight sent before it): compute lists sent after
//!   it go behind it, so that it never reads a piece a later flight is
//!   writing.
//!
//! Settles and the title's fence waits order the queues on the CPU: what
//! they wait for has run.

use windows::Win32::Graphics::Direct3D12::{D3D12_COMMAND_LIST_TYPE, D3D12_COMMAND_LIST_TYPE_COMPUTE, D3D12_COMMAND_LIST_TYPE_DIRECT};

/// The host queue of the title's graphics queue, of the layer's own sends,
/// presents and synchronous submissions.
pub(crate) const GRAPHICS: usize = 0;

/// Only direct title recordings guarantee graphics order, even when compute is remapped.
pub(crate) fn direct_recording(kind: Option<u32>) -> bool {
    kind == Some(D3D12_COMMAND_LIST_TYPE_DIRECT.0 as u32)
}

/// The separate host queue for compute submissions when routing is split.
pub(crate) const COMPUTE: usize = 1;

/// Native engine for independent compute submissions.
pub(crate) const COMPUTE_TYPE: D3D12_COMMAND_LIST_TYPE = D3D12_COMMAND_LIST_TYPE_COMPUTE;

// Enable by default and remove after Windows NVIDIA, Windows AMD and Proton validation.
const NATIVE: &str = "LARP_NATIVE_COMPUTE_QUEUE";

fn selected_type(shared: bool, native: Option<bool>) -> D3D12_COMMAND_LIST_TYPE {
    if shared || native != Some(true) { D3D12_COMMAND_LIST_TYPE_DIRECT } else { COMPUTE_TYPE }
}

/// The type used both to create the second queue and to select its lists.
pub(crate) fn compute_type() -> D3D12_COMMAND_LIST_TYPE {
    static KIND: std::sync::OnceLock<D3D12_COMMAND_LIST_TYPE> = std::sync::OnceLock::new();
    *KIND.get_or_init(|| selected_type(one(), larp_core::switch::asked(NATIVE)))
}

/// Physical queue capable of executing a closed host list.
pub(crate) fn physical(logical: usize, compute: bool, native: bool) -> usize {
    if !native { logical } else if compute { COMPUTE } else { GRAPHICS }
}

/// Bridge changes of physical queue on the logical submission's timeline.
pub(crate) fn handoff(
    current: &mut usize,
    next: usize,
    signal: impl FnOnce(usize) -> u64,
    wait: impl FnOnce(usize, u64),
) {
    if *current != next {
        wait(next, signal(*current));
        *current = next;
    }
}

/// The title's queue kind (`D3D12_COMMAND_LIST_TYPE`: 2 compute) as the
/// host queue its submissions run on.
pub(crate) fn for_kind(kind: u32) -> usize {
    for_kind_with(kind, one())
}

fn for_kind_with(kind: u32, one_queue: bool) -> usize {
    if kind == 2 && !one_queue { COMPUTE } else { GRAPHICS }
}

const ONE_QUEUE: &str = "LARP_ONE_QUEUE";

fn parse_one_queue(value: Option<&std::ffi::OsStr>) -> bool {
    larp_core::switch::asked_in(ONE_QUEUE, value).unwrap_or(false)
}

fn one() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_one_queue(std::env::var_os(ONE_QUEUE).as_deref()))
}

/// Report the selected submission route when the host creates its queues.
pub(crate) fn log_routing() {
    if one() {
        tracing::info!("host queues: graphics and compute share the DIRECT graphics queue (LARP_ONE_QUEUE opt-in)");
    } else if compute_type() == D3D12_COMMAND_LIST_TYPE_DIRECT {
        tracing::info!("host queues: compute uses a second DIRECT queue");
    } else {
        tracing::info!("host queues: compute uses a COMPUTE queue with DIRECT fallback");
    }
}

/// The other host queue.
pub(crate) const fn other(queue: usize) -> usize {
    1 - queue
}

/// A host queue's name for the log.
pub(crate) fn name(queue: usize) -> &'static str {
    if queue == COMPUTE { "compute" } else { "graphics" }
}

/// Why a host queue was told to wait for the other ([`waited`]): a value
/// wait of the title's met by a flight's bottom-of-pipe write.
pub(crate) const WHY_TITLE: usize = 0;
/// Its lists, or the layer's work in them (copies on the card, the
/// compare of copies in the card's memory, fills on the card), touch a
/// texture or a range of a host copy that a flight of the other queue
/// touches, one of the two writing it (a texture: or taking it to a copy
/// layout and back for a copy back).
pub(crate) const WHY_SHARED: usize = 1;
/// Actual waits by the winning flight's reason, in SharedReason order.
#[cfg(feature = "diagnostics")]
pub(crate) static SHARED_REASONS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];
/// The layer's sends to the graphics queue: there, a send ahead of its
/// lists (readback objects' bytes and textures up, card copies, the
/// relay's fetch, tile mappings) touching what a compute
/// flight names; on
/// the compute queue, the lists behind the sends before them. (The copy
/// queue's are not waits for the other queue.)
pub(crate) const WHY_SEND: usize = 2;
/// A send on the graphics queue, or a texture a submission does not write
/// that the layer takes to a copy layout and back, where the layer cannot
/// tell whether a flight of the other queue
/// reads it (views picked from a heap by a computed index are not
/// tracked): behind every flight of the other queue. Or a texture a flight
/// of the other queue takes to a copy layout and back that the
/// submission may reach so: behind that flight.
pub(crate) const WHY_UNTOLD: usize = 3;
/// A title list with a wait for earlier work (its setup lists, run before
/// a list that reuses a transient page another queue released): behind
/// everything submitted before it on the other host queue.
pub(crate) const WHY_SETUP: usize = 4;
/// On the compute queue: behind the relay's fetch of card copies' pieces
/// on the graphics queue (a wait on the relay's own fence).
pub(crate) const WHY_FETCH: usize = 5;
/// Internal physical queue change, independent of title value waits.
pub(crate) const WHY_HANDOFF: usize = 6;
/// The reasons counted.
#[cfg(feature = "diagnostics")]
const WHYS: usize = WHY_HANDOFF + 1;

#[cfg(feature = "diagnostics")]
static RUNS: [std::sync::atomic::AtomicU64; 4] = [const { std::sync::atomic::AtomicU64::new(0) }; 4];

/// Count switches even where the source fence has already completed.
#[cfg(feature = "diagnostics")]
pub(crate) fn switched(to: usize) {
    RUNS[to].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Count physical list types, excluding the bridge back to the logical queue.
#[cfg(feature = "diagnostics")]
pub(crate) fn submitted_types(logical: usize, seen: [bool; 2], mixed_groups: u64) {
    use std::sync::atomic::Ordering::Relaxed;
    if logical == COMPUTE && seen[GRAPHICS] && !seen[COMPUTE] {
        RUNS[2].fetch_add(1, Relaxed);
    }
    RUNS[3].fetch_add(mixed_groups, Relaxed);
}

/// Diagnostics, since the last report, per host queue: the title's
/// submissions prepared for it, the `ExecuteCommandLists` of their lists,
/// of them those sent with work of the other queue the card may still run
/// that the queue was not told to wait for, the waits for the other queue
/// it was told by reason.
#[cfg(feature = "diagnostics")]
static COUNTS: [[std::sync::atomic::AtomicU64; 3 + WHYS]; 2] =
    [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3 + WHYS] }; 2];
/// Diagnostics, since the last report, per host queue: of the submissions
/// that were told to wait for [`WHY_UNTOLD`] by them, the textures
/// `crate::host`'s `untold` found in the submissions, and those its
/// `bracketed` found in the other queue's flights.
#[cfg(feature = "diagnostics")]
static UNTOLD: [[std::sync::atomic::AtomicU64; 2]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 2] }; 2];
/// Diagnostics, since the last report: the graphics queue's waits for
/// [`WHY_UNTOLD`] asked by a send of the layer's, by the send's kind (the
/// `SEND_` places).
#[cfg(feature = "diagnostics")]
static UNTOLD_SENDS: [std::sync::atomic::AtomicU64; 6] = [const { std::sync::atomic::AtomicU64::new(0) }; 6];

/// The kinds of the layer's sends to the graphics queue that go behind the
/// compute flights (`crate::host::Host::graphics_send`): the readback
/// objects' bytes, the texture events' uploads, the mip handles' copies,
/// the uploads into title texture objects, the sends to copies in the
/// card's memory with the card copies between host copies, and the tile
/// mappings of reserved buffers taken out (`crate::sparse`).
pub(crate) const SEND_READBACK: usize = 0;
pub(crate) const SEND_EVENT_TEXTURES: usize = 1;
pub(crate) const SEND_MIP_HANDLES: usize = 2;
pub(crate) const SEND_OBJECT_TEXTURES: usize = 3;
pub(crate) const SEND_COPIES: usize = 4;
pub(crate) const SEND_TILES: usize = 5;

/// Diagnostics, since the last report, per host queue: of its
/// submissions against the flights of the other queue the card may still
/// run that the title's waits leave unordered, the pairs where one writes
/// a texture the other touches, a range of a host copy the other touches,
/// and the pairs that both name a copy of memory the GPU owns or a buffer
/// object.
#[cfg(feature = "diagnostics")]
static UNORDERED: [[std::sync::atomic::AtomicU64; 3]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3] }; 2];
/// Diagnostics, since the last report: settles that waited for compute
/// flights.
#[cfg(feature = "diagnostics")]
static SETTLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Diagnostics, since the last report, per host queue: title lists
/// submitted again with no reset since their last submission; of them,
/// those with a wait for earlier work; and those whose first submission
/// did work besides (not run again).
#[cfg(feature = "diagnostics")]
static REPEATS: [[std::sync::atomic::AtomicU64; 3]; 2] = [const { [const { std::sync::atomic::AtomicU64::new(0) }; 3] }; 2];

/// A title list is submitted to host queue `queue` again with no reset
/// since; whether it holds a wait for earlier work, and whether its first
/// submission did other work (diagnostics).
pub(crate) fn repeated(queue: usize, syncs: bool, worked: bool) {
    #[cfg(feature = "diagnostics")]
    for (i, on) in [true, syncs, worked].into_iter().enumerate() {
        if on {
            REPEATS[queue][i].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, syncs, worked);
}

#[cfg(feature = "diagnostics")]
fn count(queue: usize, at: usize) {
    COUNTS[queue][at].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// A submission is prepared for host queue `queue` (diagnostics).
pub(crate) fn submitted(queue: usize) {
    #[cfg(feature = "diagnostics")]
    count(queue, 0);
    #[cfg(not(feature = "diagnostics"))]
    let _ = queue;
}

/// A submission's lists went to host queue `queue`; `beside`: the other
/// queue had work the card may still run that this one was not told to
/// wait for (diagnostics).
pub(crate) fn sent(queue: usize, beside: bool) {
    #[cfg(feature = "diagnostics")]
    {
        count(queue, 1);
        if beside {
            count(queue, 2);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, beside);
}

/// Host queue `queue` was told to wait for the other, for `why`
/// (diagnostics).
pub(crate) fn waited(queue: usize, why: usize) {
    #[cfg(feature = "diagnostics")]
    count(queue, 3 + why);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, why);
}

/// The textures `crate::host`'s `untold` and `bracketed` found for a
/// submission to host queue `queue`; `waited`: the queue was told to wait
/// for [`WHY_UNTOLD`] by them (diagnostics).
pub(crate) fn untold_textures(queue: usize, found: [u32; 2], waited: bool) {
    #[cfg(feature = "diagnostics")]
    if waited {
        for (c, n) in UNTOLD[queue].iter().zip(found) {
            c.fetch_add(u64::from(n), std::sync::atomic::Ordering::Relaxed);
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, found, waited);
}

/// The graphics queue was told to wait for [`WHY_UNTOLD`] by a send of the
/// layer's of `kind` (a `SEND_` place; diagnostics).
pub(crate) fn untold_send(kind: usize) {
    #[cfg(feature = "diagnostics")]
    UNTOLD_SENDS[kind].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = kind;
}

/// A settle waited while compute flights were in the air (diagnostics).
pub(crate) fn settled() {
    #[cfg(feature = "diagnostics")]
    SETTLED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Pairs of a submission to host queue `queue` and flights of the other
/// queue that the title's waits leave unordered: one writing a texture the
/// other touches, one writing a range of a host copy the other touches,
/// both naming a copy of memory the GPU owns or a buffer object
/// (diagnostics).
pub(crate) fn unordered(queue: usize, pairs: [u64; 3]) {
    #[cfg(feature = "diagnostics")]
    for (c, n) in UNORDERED[queue].iter().zip(pairs) {
        c.fetch_add(n, std::sync::atomic::Ordering::Relaxed);
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = (queue, pairs);
}

/// Kinds of the title's bottom-of-pipe writes ([`write`]): a value of 32
/// or 64 bits, the GPU clock, the system clock.
pub(crate) const WRITE_VALUE32: usize = 0;
pub(crate) const WRITE_VALUE64: usize = 1;
pub(crate) const WRITE_GPU_CLOCK: usize = 2;
pub(crate) const WRITE_SYSTEM_CLOCK: usize = 3;
/// What became of a value write ([`write`]): at memory a value wait has
/// named; of those, the host list ended at it, the write joined to the
/// host list before (nothing recorded between), left to its flight's end
/// for want of a host list.
pub(crate) const WRITE_WAITED: usize = 4;
pub(crate) const WRITE_ENDED: usize = 5;
pub(crate) const WRITE_JOINED: usize = 6;
pub(crate) const WRITE_NO_LIST: usize = 7;

/// Diagnostics, since the last report: the title's bottom-of-pipe writes by
/// kind and what became of them (the `WRITE_` places); per host queue, the
/// groups its submissions were sent in beyond one each (each an
/// `ExecuteCommandLists` and a fence signal: a list ending at a value
/// write); waits for memory values met by a flight's write at a mark
/// before the flight's end, and at its end.
#[cfg(feature = "diagnostics")]
static WRITES: [std::sync::atomic::AtomicU64; 12] = [const { std::sync::atomic::AtomicU64::new(0) }; 12];

/// A bottom-of-pipe write of the title's, or what became of one (a
/// `WRITE_` place; diagnostics).
pub(crate) fn write(what: usize) {
    #[cfg(feature = "diagnostics")]
    WRITES[what].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = what;
}

/// A submission to host queue `queue` was sent in one more group
/// (diagnostics).
pub(crate) fn marked(queue: usize) {
    #[cfg(feature = "diagnostics")]
    WRITES[8 + queue].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = queue;
}

/// A wait for a memory value was met by the write of a flight in the air;
/// `early`: from a mark before the flight's end (diagnostics).
pub(crate) fn met_at(early: bool) {
    #[cfg(feature = "diagnostics")]
    WRITES[if early { 10 } else { 11 }].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = early;
}

/// The diagnostics report's line of the bottom-of-pipe writes, per frame.
#[cfg(feature = "diagnostics")]
fn writes_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    let w = WRITES.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    tracing::debug!(
        "  bottom-of-pipe writes of the title per frame: values of 32 bits {:.1}, of 64 bits {:.1}, the GPU clock \
         {:.1}, the system clock {:.1}; of the values, {:.1} at memory a value wait has named: their host list \
         ended there {:.1}, joined to the host list before with nothing between {:.1}, left to their flight's end \
         for want of a host list {:.1}; groups the submissions were sent in beyond one each (an \
         ExecuteCommandLists and a fence signal each): graphics {:.1}, compute {:.1}; waits for memory values met \
         by a flight's write: from a mark before the flight's end {:.1}, from its end {:.1}",
        w[WRITE_VALUE32],
        w[WRITE_VALUE64],
        w[WRITE_GPU_CLOCK],
        w[WRITE_SYSTEM_CLOCK],
        w[WRITE_WAITED],
        w[WRITE_ENDED],
        w[WRITE_JOINED],
        w[WRITE_NO_LIST],
        w[8 + GRAPHICS],
        w[8 + COMPUTE],
        w[10],
        w[11],
    );
}

/// The diagnostics report's line, per frame.
#[cfg(feature = "diagnostics")]
pub(crate) fn line(frames: f64) {
    writes_line(frames);
    crate::list::report_routes(frames);
    use std::sync::atomic::Ordering::Relaxed;
    let c = COUNTS.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let u = UNORDERED.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let settled = SETTLED.swap(0, Relaxed) as f64 / frames;
    let r = REPEATS.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let (g, k) = (&c[GRAPHICS], &c[COMPUTE]);
    let why = |q: &[f64; 3 + WHYS], why: usize| q[3 + why];
    let [buf, tex, unknown_buf, rt] = SHARED_REASONS.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames);
    tracing::debug!("WHY_SHARED per frame: tex={tex:.2} buf={buf:.2} unknown_buf={unknown_buf:.2} rt={rt:.2}");
    let runs = RUNS.each_ref().map(|n| n.swap(0, Relaxed) as f64 / frames);
    tracing::debug!("queue runs per frame: direct->compute={:.1} compute->direct={:.1} all_direct_compute={:.1} mixed_groups={:.1} handoff waits graphics={:.1} compute={:.1}",
        runs[COMPUTE], runs[GRAPHICS], runs[2], runs[3], why(g, WHY_HANDOFF), why(k, WHY_HANDOFF));
    let t = UNTOLD.each_ref().map(|q| q.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames));
    let sends = UNTOLD_SENDS.each_ref().map(|c| c.swap(0, Relaxed) as f64 / frames);
    let untold = |q: usize| {
        format!(
            "{:.1} textures of the submissions told to wait by theirs, taken to a copy layout for a copy back and not \
             written, {:.1} of the flights they were told to wait for, taken to a copy layout for a copy back behind \
             the flight and not named by the submission",
            t[q][0], t[q][1]
        )
    };
    let (untold_g, untold_k) = (untold(GRAPHICS), untold(COMPUTE));
    tracing::debug!(
        "  host queues per frame: graphics {:.1} submissions prepared, {:.1} sent with their lists, {:.1} of them \
         with compute work on the card they were not told to wait for; {:.1} waits for compute flights (the title's \
         value waits {:.1}, a texture or range both touch {:.1}, a send touching what a flight names {:.1}, could \
         not tell {:.1} ({untold_g}; of the waits, asked by the layer's sends: {:.1} readback objects' bytes, {:.1} \
         the texture events' uploads, {:.1} the mip handles' copies, {:.1} uploads into texture objects, {:.1} sends \
         to copies in the card's memory and card copies, {:.1} tile mappings taken out), a title list's wait for \
         earlier work {:.1}, handoff={:.1}); {settled:.1} settles with compute flights in the air; compute {:.1} prepared, {:.1} \
         sent, {:.1} of them with graphics work on the card they were not told to wait for; {:.1} waits for the \
         graphics queue, each by what asked the furthest (the title's value waits {:.1}, the sends ahead of them \
         {:.1}, a texture or range both touch {:.1}, could not tell {:.1} ({untold_k}), a title list's wait for earlier work {:.1}, the relay's fetch of card \
         copies' pieces {:.1}, handoff={:.1}); title lists submitted again with no reset since: graphics {:.1} ({:.1} with a wait \
         for earlier work, {:.1} whose first submission did other work, not run again), compute {:.1} ({:.1}, \
         {:.1}); pairs the title's waits leave unordered, one writing what the other touches (0 if the title's \
         fences order all it shares between its queues; the layer orders those it sees): a graphics submission \
         against compute flights {:.1} by textures, {:.1} by ranges of host copies, a compute submission against \
         graphics flights {:.1}, {:.1}; such pairs that both name a copy of memory the GPU owns or a buffer object \
         (reads and writes not told apart; the layer does nothing to those in a list and leaves them to the \
         title's fences): {:.1}, {:.1}",
        g[0],
        g[1],
        g[2],
        g[3..].iter().sum::<f64>(),
        why(g, WHY_TITLE),
        why(g, WHY_SHARED),
        why(g, WHY_SEND),
        why(g, WHY_UNTOLD),
        sends[SEND_READBACK],
        sends[SEND_EVENT_TEXTURES],
        sends[SEND_MIP_HANDLES],
        sends[SEND_OBJECT_TEXTURES],
        sends[SEND_COPIES],
        sends[SEND_TILES],
        why(g, WHY_SETUP),
        why(g, WHY_HANDOFF),
        k[0],
        k[1],
        k[2],
        k[3..].iter().sum::<f64>(),
        why(k, WHY_TITLE),
        why(k, WHY_SEND),
        why(k, WHY_SHARED),
        why(k, WHY_UNTOLD),
        why(k, WHY_SETUP),
        why(k, WHY_FETCH),
        why(k, WHY_HANDOFF),
        r[GRAPHICS][0],
        r[GRAPHICS][1],
        r[GRAPHICS][2],
        r[COMPUTE][0],
        r[COMPUTE][1],
        r[COMPUTE][2],
        u[GRAPHICS][0],
        u[GRAPHICS][1],
        u[COMPUTE][0],
        u[COMPUTE][1],
        u[GRAPHICS][2],
        u[COMPUTE][2],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run alone with cargo test -p larp-gpu --lib native_compute_submission -- --ignored --nocapture
    #[test]
    #[ignore = "requires a compatible D3D12 hardware device"]
    fn native_compute_submission() {
        let Some(host) = crate::host::host() else {
            eprintln!("SKIPPED: no compatible D3D12 device");
            return;
        };
        if matches!(crate::host::host_vendor(), 0 | 0x1414) || compute_type() != COMPUTE_TYPE {
            eprintln!("SKIPPED: software or unknown adapter, or native compute disabled");
            return;
        }
        let debug = crate::barriers::scope_hardware_test::Callback::strict(host);
        if crate::host::d3d12_debug_on() {
            assert!(debug.is_some(), "D3D12 Debug Layer unavailable");
        }
        let compute = host.counted_list(true, crate::allocators::COMPUTE).expect("compute list");
        assert!(compute.compute_list && !compute.is_direct);
        crate::barriers::sync_on(&compute.list).expect("compute enhanced barrier");
        let _compute_work = crate::barriers::scope_hardware_test::copy_work(&compute);
        compute.close();
        let direct = host.new_list().expect("direct fallback");
        crate::barriers::sync_on(&direct.list).expect("direct enhanced barrier");
        let _direct_work = crate::barriers::scope_hardware_test::copy_work(&direct);
        direct.close();
        host.execute(&[&compute, &direct]);
        // SAFETY: the synchronous submission has returned and the device is live.
        unsafe { host.device.GetDeviceRemovedReason() }.expect("submission completed");
        if let Some(callback) = &debug {
            callback.assert_no_warnings();
        }
    }

    #[test]
    fn compute_route_and_graphics_fallback() {
        let select = |v: Option<&str>| selected_type(false, larp_core::switch::asked_in(NATIVE, v.map(AsRef::as_ref)));
        assert_eq!(select(None), D3D12_COMMAND_LIST_TYPE_DIRECT);
        assert_eq!(select(Some("0")), D3D12_COMMAND_LIST_TYPE_DIRECT);
        assert_eq!(select(Some("1")), D3D12_COMMAND_LIST_TYPE_COMPUTE);
        assert_eq!(selected_type(true, Some(true)), D3D12_COMMAND_LIST_TYPE_DIRECT);
        assert_eq!(physical(COMPUTE, false, true), GRAPHICS);
        assert_eq!(physical(COMPUTE, true, true), COMPUTE);
        assert_eq!(physical(COMPUTE, false, false), COMPUTE);
    }

    #[test]
    fn mixed_lists_return_to_the_logical_fence() {
        for (one, native, expected) in [
            ("0", "0", vec![]),
            ("1", "1", vec![]),
            ("0", "1", vec![(GRAPHICS, 11), (COMPUTE, 10)]),
        ] {
            let shared = parse_one_queue(Some(one.as_ref()));
            let enabled = selected_type(shared, larp_core::switch::asked_in(NATIVE, Some(native.as_ref()))) == COMPUTE_TYPE;
            let logical = for_kind_with(2, shared);
            let mut current = logical;
            let mut waits = Vec::new();
            for next in [physical(logical, enabled, enabled), physical(logical, false, enabled), logical] {
                handoff(&mut current, next, |q| 10 + q as u64, |q, value| waits.push((q, value)));
            }
            assert_eq!(waits, expected);
            assert_eq!(current, logical);
        }
    }

    #[test]
    fn one_queue_defaults_to_off() {
        for value in [None, Some(" "), Some("invalid")] {
            assert!(!parse_one_queue(value.map(std::ffi::OsStr::new)));
        }
    }

    #[test]
    fn one_queue_accepts_explicit_switch_words() {
        for value in ["0", " 0 ", "off", "False", "no"] {
            assert!(!parse_one_queue(Some(value.as_ref())));
        }
        for value in ["1", " 1 \r\n", "on", "True", "yes"] {
            assert!(parse_one_queue(Some(value.as_ref())));
        }
    }

    #[test]
    fn only_compute_submissions_move_to_the_second_queue() {
        assert_eq!(for_kind_with(0, true), GRAPHICS);
        assert_eq!(for_kind_with(2, true), GRAPHICS);
        assert_eq!(for_kind_with(0, false), GRAPHICS);
        assert_eq!(for_kind_with(2, false), COMPUTE);
    }
}
