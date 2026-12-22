//! Once-a-minute process memory, disk-write, paging, and commit-by-owner
//! diagnostics, run off the presenting thread.
//!
//! `crate::shadow::memory_line` triggers [`schedule`] once a minute (and at the
//! first report) via a non-blocking send to a dedicated `larp-memory-report`
//! thread. [`start`] initializes that worker during app startup, before title
//! and presenting threads begin, so the first report does not create a thread
//! on the present path. A host that never calls it still gets the worker,
//! made by the first [`schedule`], rather than losing the memory lines.
//!
//! Process-memory sampling (`K32GetProcessMemoryInfo`) and the optional
//! `VirtualQuery` + `K32QueryWorkingSetEx` address-space walk both run on the
//! background thread. The walk is opt-in (`LARP_LOG_MEMORY_MAP=1`, off by
//! default) and attributes committed and resident bytes across owner buckets
//! in small 512-page (2 MiB) working-set batches.

use std::sync::{Mutex, OnceLock, mpsc};

use larp_core::commit::{PageFileUsage, SystemPaging};

use crate::host::{AllocatorCommit, ProcessIo, ProcessMemory, TitleMemorySnapshot};

// One-slot queue: diagnostics are best-effort and must never back-pressure a
// presenting thread. start eagerly initializes it during app startup.
static QUEUE: OnceLock<Option<mpsc::SyncSender<fn()>>> = OnceLock::new();

fn create_queue() -> Option<mpsc::SyncSender<fn()>> {
    let (tx, rx) = mpsc::sync_channel::<fn()>(1);
    match std::thread::Builder::new()
        .name("larp-memory-report".into())
        .spawn(move || {
            for job in rx {
                job();
            }
        }) {
        Ok(_) => Some(tx),
        Err(error) => {
            tracing::warn!(
                "memory report: its thread could not be started ({error}); the memory lines are not written in this run (said once)"
            );
            None
        }
    }
}

fn queue(slot: &OnceLock<Option<mpsc::SyncSender<fn()>>>) -> Option<&mpsc::SyncSender<fn()>> {
    slot.get_or_init(create_queue).as_ref()
}

fn schedule_on(slot: &OnceLock<Option<mpsc::SyncSender<fn()>>>, work: fn()) -> bool {
    queue(slot).is_some_and(|queue| queue.try_send(work).is_ok())
}

/// Starts the worker during app startup, before title/present threads begin.
/// Returns false if the OS could not create the worker; reports are then disabled.
pub(crate) fn start() -> bool {
    queue(&QUEUE).is_some()
}

/// Dispatches work without blocking. The normal app starts the worker before
/// the present loop; hosts that skip start lazily initialize it on first use.
/// The diagnostic work itself always runs on the worker thread.
pub(crate) fn schedule(work: fn()) {
    let _ = schedule_on(&QUEUE, work);
}

/// Whether `LARP_LOG_MEMORY_MAP` opts into the background address-space walk.
fn memory_map_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::on("LARP_LOG_MEMORY_MAP"))
}

/// Raw disk and paging sample captured at one minute report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PagingSample {
    io: Option<ProcessIo>,
    page_faults: Option<u32>,
    page_file: Option<PageFileUsage>,
    system_paging: Option<SystemPaging>,
}

/// Snapshot of commit owners captured at one minute report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OwnerSnapshot {
    shared_commit: Option<u64>,
    title: Option<TitleMemorySnapshot>,
    allocator: Option<AllocatorCommit>,
    wc_use: Option<[u64; 3]>,
    wc_demand: Option<crate::wcdemand::Snapshot>,
    pager: Option<crate::pager::Snapshot>,
}

fn mib(bytes: u64) -> u64 {
    bytes >> 20
}

fn signed_mib_delta(now: u64, prev: u64) -> i64 {
    (mib(now) as i64).saturating_sub(mib(prev) as i64)
}

fn pages_to_mib(pages: u64, page_size: u64) -> u64 {
    pages.saturating_mul(page_size) >> 20
}

/// Formats the process I/O, process page-fault, and system page-file-usage line.
fn format_disk_and_pagefile_line(now: PagingSample, prev: Option<PagingSample>) -> String {
    let io_part = match now.io {
        Some(io) => match prev.and_then(|p| p.io) {
            Some(old) => {
                let d_bytes = io.write_bytes.saturating_sub(old.write_bytes);
                let d_ops = io.write_ops.saturating_sub(old.write_ops);
                format!(
                    "process writes {} MB (+{} MB) in {} ops (+{})",
                    mib(io.write_bytes),
                    mib(d_bytes),
                    io.write_ops,
                    d_ops,
                )
            }
            None => format!(
                "process writes {} MB in {} ops",
                mib(io.write_bytes),
                io.write_ops,
            ),
        },
        None => "process writes not available".to_owned(),
    };
    let faults_part = match now.page_faults {
        Some(faults) => match prev.and_then(|p| p.page_faults) {
            Some(old) => format!(
                "process page faults (all, soft + hard) {faults} (+{})",
                faults.wrapping_sub(old),
            ),
            None => format!("process page faults (all, soft + hard) {faults}"),
        },
        None => "process page faults not available".to_owned(),
    };
    let pagefile_part = match now.page_file {
        Some(pf) if pf.count == 0 => "page file none".to_owned(),
        Some(pf) => match prev.and_then(|p| p.page_file).filter(|p| p.count > 0) {
            Some(old) => format!(
                "page file in use {} of {} MB ({:+} MB)",
                mib(pf.in_use),
                mib(pf.size),
                signed_mib_delta(pf.in_use, old.in_use),
            ),
            None => format!("page file in use {} of {} MB", mib(pf.in_use), mib(pf.size)),
        },
        None => "page file in use not available".to_owned(),
    };
    format!("  disk and paging: {io_part}; {pagefile_part}; {faults_part}")
}

/// Formats the system-wide page-file write and hard-fault read line.
fn format_system_paging_line(now: PagingSample, prev: Option<PagingSample>) -> String {
    match now.system_paging {
        Some(sys) => match prev.and_then(|p| p.system_paging) {
            Some(old) => {
                let d = sys.delta_since(old);
                format!(
                    "  system paging: page-file writes {} pages ({} MB, +{} pages / +{} MB in +{} IOs); \
                     hard-fault reads {} pages ({} MB, +{} pages / +{} MB in +{} IOs)",
                    sys.pagefile_write_pages,
                    pages_to_mib(u64::from(sys.pagefile_write_pages), sys.page_size),
                    d.pagefile_write_pages,
                    pages_to_mib(d.pagefile_write_pages, sys.page_size),
                    d.pagefile_write_ios,
                    sys.hard_fault_read_pages,
                    pages_to_mib(u64::from(sys.hard_fault_read_pages), sys.page_size),
                    d.hard_fault_read_pages,
                    pages_to_mib(d.hard_fault_read_pages, sys.page_size),
                    d.hard_fault_read_ios,
                )
            }
            None => format!(
                "  system paging: page-file writes {} pages ({} MB, {} IOs); \
                 hard-fault reads {} pages ({} MB, {} IOs)",
                sys.pagefile_write_pages,
                pages_to_mib(u64::from(sys.pagefile_write_pages), sys.page_size),
                sys.pagefile_write_ios,
                sys.hard_fault_read_pages,
                pages_to_mib(u64::from(sys.hard_fault_read_pages), sys.page_size),
                sys.hard_fault_read_ios,
            ),
        },
        None => "  system paging: not available".to_owned(),
    }
}

/// Formats the commit-by-owner line (shared commit, title xmem, Rust allocator).
fn format_commit_owners_line(owners: OwnerSnapshot) -> String {
    let shared = match owners.shared_commit {
        Some(b) => format!("shared commit {} MB", mib(b)),
        None => "shared commit not available".to_owned(),
    };
    let title = match owners.title {
        Some(t) => match (t.tracks_reservations, t.tracked_total) {
            (true, Some(total)) => format!(
                "title memory (xmem) {} MB (heap {} MB, physical pages {} MB)",
                mib(total),
                mib(t.heap),
                mib(t.physical),
            ),
            // Tracked, and no walk of the reservations has completed yet.
            (true, None) => format!(
                "title memory (xmem) total not available (LARP_TITLE_MEMORY=title, no complete walk of the reservations yet; heap {} MB, physical pages {} MB)",
                mib(t.heap),
                mib(t.physical),
            ),
            (false, _) => format!(
                "title memory (xmem) reservations not tracked (LARP_TITLE_MEMORY=process; heap {} MB, physical pages {} MB)",
                mib(t.heap),
                mib(t.physical),
            ),
        },
        None => "title memory (xmem) not available".to_owned(),
    };
    let alloc = match owners.allocator {
        Some(a) => format!(
            "rust allocator (mimalloc) {} MB committed ({} MB reserved)",
            mib(a.committed),
            mib(a.reserved),
        ),
        None => "rust allocator (mimalloc) not available".to_owned(),
    };
    format!("  commit by owner: {shared}; {title}; {alloc}")
}

/// Formats the write-combined heap and streamed arena commit line. Both
/// parts are always said: where the title's heap is not known or the arena
/// is not open the line says that, so it is written every minute and its
/// absence never has to be read.
fn format_heaps_and_arena_line(owners: OwnerSnapshot) -> String {
    let wc = match (owners.wc_demand, owners.wc_use) {
        (Some(d), Some([used, size, _])) => {
            let reserved = if size > 0 { size } else { d.reserved };
            let refused = if d.refused > 0 {
                format!(", {} refused", d.refused)
            } else {
                String::new()
            };
            Some(format!(
                "write-combined heap reserved {} MB, handed out {} MB, committed credit {} MB (peak {} MB), {} fault pages{refused}",
                mib(reserved),
                mib(used),
                mib(d.committed_credit),
                mib(d.peak_credit),
                d.fault_pages,
            ))
        }
        (Some(d), None) => {
            let refused = if d.refused > 0 {
                format!(", {} refused", d.refused)
            } else {
                String::new()
            };
            Some(format!(
                "write-combined heap reserved {} MB, committed credit {} MB (peak {} MB), {} fault pages{refused}",
                mib(d.reserved),
                mib(d.committed_credit),
                mib(d.peak_credit),
                d.fault_pages,
            ))
        }
        (None, Some([used, size, _])) if size > 0 => Some(format!(
            "write-combined heap reserved {} MB (committed whole), handed out {} MB",
            mib(size),
            mib(used),
        )),
        _ => None,
    };
    let arena = owners.pager.map(|p| {
        format!(
            "streamed arena committed {} MB, handed out {} MB, warm pool {} MB, resting {} blocks ({} MB); \
             placed-texture pages decommitted {} MB now ({} MB ever, {} MB recommitted, {} faults)",
            mib(p.committed),
            mib(p.handed_out),
            mib(p.warm_pool),
            p.resting_blocks,
            mib(p.resting_bytes),
            mib(p.placed_decommitted_now),
            mib(p.placed_decommitted_ever),
            mib(p.placed_recommitted),
            p.placed_faults,
        )
    });
    let wc = wc.unwrap_or_else(|| "write-combined heap not available".to_owned());
    let arena = arena.unwrap_or_else(|| "streamed arena not open".to_owned());
    format!("  heaps and arena: {wc}; {arena}")
}

/// Logs the disk/paging, commit-by-owner, heaps/arena, and optional
/// address-space lines using the `mem` snapshot already read by
/// `shadow::memory_line`. Runs on the `larp-memory-report` thread.
pub(crate) fn log_after_memory_line(mem: ProcessMemory) {
    static LAST: Mutex<Option<PagingSample>> = Mutex::new(None);
    let sample = PagingSample {
        io: crate::host::process_io(),
        page_faults: mem.page_faults,
        page_file: larp_core::commit::page_file_usage(),
        system_paging: larp_core::commit::system_paging(),
    };
    let prev = {
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        last.replace(sample)
    };
    tracing::info!("{}", format_disk_and_pagefile_line(sample, prev));
    tracing::info!("{}", format_system_paging_line(sample, prev));

    let owners = OwnerSnapshot {
        shared_commit: mem.shared_commit,
        title: crate::host::title_memory(),
        allocator: crate::host::allocator_commit(),
        wc_use: crate::hostmem::title_wc_heap_use(),
        wc_demand: crate::wcdemand::snapshot(),
        pager: crate::pager::snapshot(),
    };
    tracing::info!("{}", format_commit_owners_line(owners));
    tracing::info!("{}", format_heaps_and_arena_line(owners));

    if memory_map_enabled() {
        let started = std::time::Instant::now();
        let summary = walk_address_space();
        let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
        tracing::info!("{}", format_address_space_line(&summary, elapsed_ms));
    }
}

/// Owner bucket for the opt-in `VirtualQuery` + `K32QueryWorkingSetEx` walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
enum Owner {
    StreamedArena = 0,
    WriteCombinedHeap = 1,
    TitleReservations = 2,
    Images = 3,
    MappedFiles = 4,
    Stacks = 5,
    OtherPrivate = 6,
}

const OWNERS: usize = 7;

impl Owner {
    const ALL: [Owner; OWNERS] = [
        Owner::StreamedArena,
        Owner::WriteCombinedHeap,
        Owner::TitleReservations,
        Owner::Images,
        Owner::MappedFiles,
        Owner::Stacks,
        Owner::OtherPrivate,
    ];

    const fn label(self) -> &'static str {
        match self {
            Owner::StreamedArena => "streamed arena",
            Owner::WriteCombinedHeap => "write-combined heap",
            Owner::TitleReservations => "title reservations",
            Owner::Images => "images",
            Owner::MappedFiles => "mapped files",
            Owner::Stacks => "stacks",
            Owner::OtherPrivate => "other private",
        }
    }
}

/// Known address ranges snapshotted before the walk, in priority order:
/// streamed arena > write-combined heap > other title reservations.
struct KnownRanges {
    arena: Option<(usize, usize)>,
    wc_heaps: Vec<(usize, usize)>,
    title_reservations: Vec<(usize, usize)>,
}

impl KnownRanges {
    fn snapshot() -> Self {
        let arena = crate::pager::arena_range();
        let (title_reservations, mut wc_heaps) = crate::regions::snapshot_ranges();
        if let Some(wc) = crate::wcdemand::range()
            && !wc_heaps.contains(&wc)
        {
            wc_heaps.push(wc);
        }
        Self { arena, wc_heaps, title_reservations }
    }

    /// Splits `[start, end)` at known range borders and emits disjoint
    /// `(sub_start, sub_end, Option<Owner>)` spans covering `[start, end)`.
    fn split(&self, start: usize, end: usize, mut emit: impl FnMut(usize, usize, Option<Owner>)) {
        if start >= end {
            return;
        }
        let mut at = start;
        while at < end {
            let owner = self.owner_at(at);
            let mut next = end;
            if let Some((b, e)) = self.arena {
                if b > at {
                    next = next.min(b);
                }
                if e > at {
                    next = next.min(e);
                }
            }
            for &(b, e) in &self.wc_heaps {
                if b > at {
                    next = next.min(b);
                }
                if e > at {
                    next = next.min(e);
                }
            }
            for &(b, e) in &self.title_reservations {
                if b > at {
                    next = next.min(b);
                }
                if e > at {
                    next = next.min(e);
                }
            }
            emit(at, next, owner);
            at = next;
        }
    }

    fn owner_at(&self, at: usize) -> Option<Owner> {
        if let Some((b, e)) = self.arena
            && b <= at
            && at < e
        {
            return Some(Owner::StreamedArena);
        }
        if self.wc_heaps.iter().any(|&(b, e)| b <= at && at < e) {
            return Some(Owner::WriteCombinedHeap);
        }
        if self.title_reservations.iter().any(|&(b, e)| b <= at && at < e) {
            return Some(Owner::TitleReservations);
        }
        None
    }
}

/// Committed and resident byte totals from one address-space walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AddressSpaceSummary {
    committed: [u64; OWNERS],
    resident: [u64; OWNERS],
    /// `false` if `K32QueryWorkingSetEx` failed (e.g. unsupported on Wine).
    resident_known: bool,
    /// Number of committed regions visited.
    regions: u64,
    /// `false` when the walk stopped before the end of the address space (a
    /// region query failed, or gave a region that does not lead on). The
    /// figures are then those of the part walked, not the process's totals.
    complete: bool,
}

impl Default for AddressSpaceSummary {
    fn default() -> Self {
        Self {
            committed: [0; OWNERS],
            resident: [0; OWNERS],
            resident_known: true,
            regions: 0,
            complete: true,
        }
    }
}

impl AddressSpaceSummary {
    fn total_committed(&self) -> u64 {
        self.committed.iter().copied().fold(0u64, u64::saturating_add)
    }

    fn total_resident(&self) -> u64 {
        self.resident.iter().copied().fold(0u64, u64::saturating_add)
    }
}

/// One region yielded by `VirtualQuery` (stripped to the fields the classifier
/// inspects, so classification is unit-testable without OS calls).
#[derive(Clone, Copy, Debug)]
struct WalkRegion {
    base: usize,
    alloc_base: usize,
    size: usize,
    committed: bool,
    guard: bool,
    kind: RegionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegionKind {
    Image,
    Mapped,
    Private,
    Other,
}

/// Accumulates `WalkRegion`s in ascending virtual-address order, tracking
/// `PAGE_GUARD` per contiguous `AllocationBase` to distinguish Windows thread
/// stacks from other private memory.
struct WalkAccumulator<'a> {
    known: &'a KnownRanges,
    summary: AddressSpaceSummary,
    pending_alloc_base: usize,
    pending_has_guard: bool,
    pending_private_committed: u64,
    pending_private_resident: u64,
}

impl<'a> WalkAccumulator<'a> {
    fn new(known: &'a KnownRanges) -> Self {
        Self {
            known,
            summary: AddressSpaceSummary::default(),
            pending_alloc_base: 0,
            pending_has_guard: false,
            pending_private_committed: 0,
            pending_private_resident: 0,
        }
    }

    fn flush_pending(&mut self) {
        if self.pending_private_committed > 0 {
            let bucket = if self.pending_has_guard {
                Owner::Stacks
            } else {
                Owner::OtherPrivate
            };
            self.summary.committed[bucket as usize] = self.summary.committed[bucket as usize]
                .saturating_add(self.pending_private_committed);
            self.summary.resident[bucket as usize] = self.summary.resident[bucket as usize]
                .saturating_add(self.pending_private_resident);
        }
        self.pending_alloc_base = 0;
        self.pending_has_guard = false;
        self.pending_private_committed = 0;
        self.pending_private_resident = 0;
    }

    fn push(&mut self, region: WalkRegion, mut resident_bytes: impl FnMut(usize, usize) -> Option<u64>) {
        if region.alloc_base != self.pending_alloc_base {
            self.flush_pending();
            self.pending_alloc_base = region.alloc_base;
        }
        if region.guard {
            self.pending_has_guard = true;
        }
        if !region.committed || region.size == 0 {
            return;
        }
        let Some(end) = region.base.checked_add(region.size) else {
            return;
        };
        self.summary.regions = self.summary.regions.saturating_add(1);
        self.known.split(region.base, end, |sub_start, sub_end, known_owner| {
            let len = (sub_end - sub_start) as u64;
            let res = if self.summary.resident_known {
                match resident_bytes(sub_start, sub_end) {
                    Some(b) => b,
                    None => {
                        self.summary.resident_known = false;
                        0
                    }
                }
            } else {
                0
            };
            let owner = match known_owner {
                Some(o) => Some(o),
                None => match region.kind {
                    RegionKind::Image => Some(Owner::Images),
                    RegionKind::Mapped => Some(Owner::MappedFiles),
                    RegionKind::Private => None,
                    RegionKind::Other => Some(Owner::OtherPrivate),
                },
            };
            match owner {
                Some(o) => {
                    self.summary.committed[o as usize] =
                        self.summary.committed[o as usize].saturating_add(len);
                    self.summary.resident[o as usize] =
                        self.summary.resident[o as usize].saturating_add(res);
                }
                None => {
                    self.pending_private_committed =
                        self.pending_private_committed.saturating_add(len);
                    self.pending_private_resident =
                        self.pending_private_resident.saturating_add(res);
                }
            }
        });
    }

    fn finish(mut self) -> AddressSpaceSummary {
        self.flush_pending();
        if !self.summary.resident_known {
            self.summary.resident = [0; OWNERS];
        }
        self.summary
    }
}

/// One walk over `0..limit`: `query` gives the region at an address, and each
/// committed region goes to the accumulator with `resident_bytes` for its
/// pieces. A query that fails, or a region that does not lead past the
/// address asked for, ends the walk early and leaves the summary marked
/// incomplete ([`AddressSpaceSummary::complete`]).
fn walk_regions(
    known: &KnownRanges,
    limit: usize,
    mut query: impl FnMut(usize) -> Option<WalkRegion>,
    mut resident_bytes: impl FnMut(usize, usize) -> Option<u64>,
) -> AddressSpaceSummary {
    let mut acc = WalkAccumulator::new(known);
    let mut addr = 0usize;
    let mut complete = true;
    while addr < limit {
        let step = query(addr).and_then(|region| {
            let next = region.base.checked_add(region.size)?;
            (region.size != 0 && next > addr).then_some((region, next))
        });
        let Some((region, next)) = step else {
            complete = false;
            break;
        };
        acc.push(region, &mut resident_bytes);
        addr = next;
    }
    let mut summary = acc.finish();
    summary.complete = complete;
    summary
}

/// Walks the process address space with `VirtualQuery` and queries page
/// residency with `K32QueryWorkingSetEx` in 512-page (2 MiB) batches.
/// Must only run off the presenting and title threads.
fn walk_address_space() -> AddressSpaceSummary {
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_IMAGE, MEM_MAPPED, MEM_PRIVATE, MEMORY_BASIC_INFORMATION, PAGE_GUARD,
        VirtualQuery,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION,
    };
    use windows_sys::Win32::System::SystemInformation::{GetSystemInfo, SYSTEM_INFO};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // Verified against Windows SDK `10.0.22621.0\um\psapi.h` (`PSAPI_WORKING_SET_EX_INFORMATION`).
    const _: () = {
        assert!(size_of::<PSAPI_WORKING_SET_EX_INFORMATION>() == 2 * size_of::<usize>());
        assert!(std::mem::offset_of!(PSAPI_WORKING_SET_EX_INFORMATION, VirtualAddress) == 0);
        assert!(
            std::mem::offset_of!(PSAPI_WORKING_SET_EX_INFORMATION, VirtualAttributes)
                == size_of::<usize>()
        );
    };

    // 512 pages = 2 MiB per `K32QueryWorkingSetEx` call keeps each kernel
    // working-set lock acquisition to tens of microseconds.
    const BATCH_PAGES: usize = 512;

    // SAFETY: `SYSTEM_INFO` is plain POD data filled on this stack by `GetSystemInfo`.
    let (page_size, max_addr) = unsafe {
        let mut sys: SYSTEM_INFO = std::mem::zeroed();
        GetSystemInfo(&mut sys);
        (sys.dwPageSize as usize, sys.lpMaximumApplicationAddress as usize)
    };
    if page_size == 0 || max_addr == 0 {
        return AddressSpaceSummary {
            resident_known: false,
            complete: false,
            ..AddressSpaceSummary::default()
        };
    }

    let known = KnownRanges::snapshot();
    let mut batch = vec![PSAPI_WORKING_SET_EX_INFORMATION::default(); BATCH_PAGES];
    // SAFETY: pseudo-handle for our own process; requires no closing.
    let process = unsafe { GetCurrentProcess() };

    let query = |addr: usize| {
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: queries our own address space into a stack-allocated `MEMORY_BASIC_INFORMATION`.
        let got = unsafe {
            VirtualQuery(
                addr as *const std::ffi::c_void,
                &mut info,
                size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if got == 0 {
            return None;
        }
        let kind = match info.Type {
            MEM_IMAGE => RegionKind::Image,
            MEM_MAPPED => RegionKind::Mapped,
            MEM_PRIVATE => RegionKind::Private,
            _ => RegionKind::Other,
        };
        Some(WalkRegion {
            base: info.BaseAddress as usize,
            alloc_base: info.AllocationBase as usize,
            size: info.RegionSize,
            committed: info.State == MEM_COMMIT,
            guard: info.Protect & PAGE_GUARD != 0,
            kind,
        })
    };
    let resident_bytes = |sub_start: usize, sub_end: usize| {
        let mut resident = 0u64;
        // A page is counted for the piece it begins in. A piece that begins
        // inside a page leaves that page to the piece before it, so a border
        // that is not on a page boundary never counts a page twice.
        let Some(mut cursor) = sub_start.checked_next_multiple_of(page_size) else {
            return Some(0);
        };
        while cursor < sub_end {
            let mut count = 0usize;
            while count < BATCH_PAGES && cursor < sub_end {
                batch[count].VirtualAddress = cursor as *mut std::ffi::c_void;
                // SAFETY: plain integer field of union, zeroed before query.
                batch[count].VirtualAttributes.Flags = 0;
                count += 1;
                let Some(step) = cursor.checked_add(page_size) else {
                    break;
                };
                cursor = step;
            }
            if count == 0 {
                break;
            }
            let cb = (count * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32;
            // SAFETY: `batch[..count]` is valid writable memory of `cb` bytes for our own process.
            let ok = unsafe { K32QueryWorkingSetEx(process, batch.as_mut_ptr().cast(), cb) } != 0;
            if !ok {
                return None;
            }
            for entry in &batch[..count] {
                // SAFETY: `Flags` is a `usize` union view; bit 0 is `Valid` per `psapi.h`.
                let flags = unsafe { entry.VirtualAttributes.Flags };
                if flags & 1 != 0 {
                    resident = resident.saturating_add(page_size as u64);
                }
            }
        }
        Some(resident)
    };
    walk_regions(&known, max_addr, query, resident_bytes)
}

/// Formats the opt-in address-space attribution line.
fn format_address_space_line(summary: &AddressSpaceSummary, elapsed_ms: f64) -> String {
    let mut parts = Vec::with_capacity(OWNERS);
    for owner in Owner::ALL {
        let c = mib(summary.committed[owner as usize]);
        if summary.resident_known {
            let r = mib(summary.resident[owner as usize]);
            parts.push(format!("{} {c} MB ({r} resident)", owner.label()));
        } else {
            parts.push(format!("{} {c} MB", owner.label()));
        }
    }
    // A walk that stopped early summed a part of the address space. Its
    // figures are not the process's totals and are not said as totals.
    let lead = if summary.complete {
        "total"
    } else {
        "walk incomplete, the part walked:"
    };
    let total = if summary.resident_known {
        format!(
            "{lead} {} MB committed ({} MB resident)",
            mib(summary.total_committed()),
            mib(summary.total_resident()),
        )
    } else {
        format!(
            "{lead} {} MB committed (resident not available)",
            mib(summary.total_committed()),
        )
    };
    format!(
        "  address space (LARP_LOG_MEMORY_MAP=1, {elapsed_ms:.1} ms, {} regions): {total}; {}",
        summary.regions,
        parts.join(", "),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_worker_start_is_idempotent() {
        assert!(super::start());
        assert!(super::start());
    }

    /// Adapted from #468: a first tick with no [`start`] before it makes the
    /// worker and runs, and a later start uses that same worker.
    #[test]
    fn schedule_without_start_makes_the_worker_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static RAN: AtomicUsize = AtomicUsize::new(0);
        fn tick() {
            RAN.fetch_add(1, Ordering::SeqCst);
        }
        let ran = |n: usize| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while RAN.load(Ordering::SeqCst) < n && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            RAN.load(Ordering::SeqCst)
        };
        let slot = OnceLock::new();
        assert!(schedule_on(&slot, tick));
        assert_eq!(ran(1), 1);
        let first: *const _ = queue(&slot).expect("the first tick made the worker");
        // As `start` does on the process's slot: no second worker.
        assert!(std::ptr::eq(queue(&slot).unwrap(), first));
        assert!(schedule_on(&slot, tick));
        assert_eq!(ran(2), 2);
    }

    const MIB: u64 = 1 << 20;

    #[allow(clippy::too_many_arguments)]
    fn sample_paging(
        write_bytes: u64,
        write_ops: u64,
        page_faults: u32,
        pf_in_use: u64,
        pf_size: u64,
        pf_writes: u32,
        pf_write_ios: u32,
        hard_reads: u32,
        hard_read_ios: u32,
    ) -> PagingSample {
        PagingSample {
            io: Some(ProcessIo { write_bytes, write_ops }),
            page_faults: Some(page_faults),
            page_file: Some(PageFileUsage { in_use: pf_in_use, size: pf_size, count: 1 }),
            system_paging: Some(SystemPaging {
                page_size: 4096,
                pagefile_write_pages: pf_writes,
                pagefile_write_ios: pf_write_ios,
                hard_fault_read_pages: hard_reads,
                hard_fault_read_ios: hard_read_ios,
            }),
        }
    }

    #[test]
    fn disk_and_paging_lines_report_values_deltas_wraparound_and_unavailable() {
        let first = sample_paging(10 * MIB, 100, u32::MAX - 4, 256 * MIB, 4096 * MIB, u32::MAX - 1, 10, 500, 50);
        let l1 = format_disk_and_pagefile_line(first, None);
        assert!(l1.contains("process writes 10 MB in 100 ops"), "{l1}");
        assert!(l1.contains("page file in use 256 of 4096 MB"), "{l1}");
        assert!(l1.contains("process page faults (all, soft + hard)"), "{l1}");
        assert!(!l1.contains("(+"), "first line has no delta: {l1}");

        let second = sample_paging(15 * MIB, 140, 5, 240 * MIB, 4096 * MIB, 254, 15, 756, 70);
        let l2 = format_disk_and_pagefile_line(second, Some(first));
        assert!(l2.contains("process writes 15 MB (+5 MB) in 140 ops (+40)"), "{l2}");
        assert!(l2.contains("page file in use 240 of 4096 MB (-16 MB)"), "{l2}");
        assert!(l2.contains("process page faults (all, soft + hard) 5 (+10)"), "{l2}");

        let s2 = format_system_paging_line(second, Some(first));
        // 256 pages * 4096 = 1 MiB.
        assert!(s2.contains("+256 pages / +1 MB in +5 IOs"), "{s2}");
        assert!(s2.contains("hard-fault reads 756 pages (2 MB, +256 pages / +1 MB in +20 IOs)"), "{s2}");

        // Unavailable queries never print fake zeros.
        let missing = PagingSample {
            io: None,
            page_faults: None,
            page_file: None,
            system_paging: None,
        };
        let lm = format_disk_and_pagefile_line(missing, Some(second));
        assert!(lm.contains("process writes not available"), "{lm}");
        assert!(lm.contains("page file in use not available"), "{lm}");
        assert!(lm.contains("process page faults not available"), "{lm}");
        assert_eq!(format_system_paging_line(missing, Some(second)), "  system paging: not available");

        // Disabled page file is distinct from an unreadable query.
        let no_pf = PagingSample {
            page_file: Some(PageFileUsage { in_use: 0, size: 0, count: 0 }),
            ..missing
        };
        assert!(format_disk_and_pagefile_line(no_pf, None).contains("page file none"));
    }

    #[test]
    fn commit_owners_and_heaps_lines_cover_tracked_untracked_and_unavailable_cases() {
        let tracked = OwnerSnapshot {
            shared_commit: Some(128 * MIB),
            title: Some(TitleMemorySnapshot {
                tracks_reservations: true,
                tracked_total: Some(8192 * MIB),
                heap: 512 * MIB,
                physical: 1024 * MIB,
            }),
            allocator: Some(AllocatorCommit { committed: 640 * MIB, reserved: 1024 * MIB }),
            wc_use: Some([300 * MIB, 2048 * MIB, 64 * MIB]),
            wc_demand: Some(crate::wcdemand::Snapshot {
                reserved: 2048 * MIB,
                committed_credit: 320 * MIB,
                peak_credit: 512 * MIB,
                fault_pages: 7,
                refused: 2,
            }),
            pager: Some(crate::pager::Snapshot {
                committed: 2000 * MIB,
                handed_out: 1800 * MIB,
                warm_pool: 120 * MIB,
                resting_blocks: 3,
                resting_bytes: 12 * MIB,
                placed_decommitted_now: 400 * MIB,
                placed_decommitted_ever: 900 * MIB,
                placed_recommitted: 50 * MIB,
                placed_faults: 4,
            }),
        };
        let c1 = format_commit_owners_line(tracked);
        assert!(c1.contains("shared commit 128 MB"), "{c1}");
        assert!(c1.contains("title memory (xmem) 8192 MB (heap 512 MB, physical pages 1024 MB)"), "{c1}");
        assert!(c1.contains("rust allocator (mimalloc) 640 MB committed (1024 MB reserved)"), "{c1}");
        let h1 = format_heaps_and_arena_line(tracked);
        assert!(
            h1.contains("write-combined heap reserved 2048 MB, handed out 300 MB, committed credit 320 MB (peak 512 MB), 7 fault pages, 2 refused"),
            "{h1}"
        );
        assert!(
            h1.contains("streamed arena committed 2000 MB, handed out 1800 MB, warm pool 120 MB, resting 3 blocks (12 MB)"),
            "{h1}"
        );
        assert!(
            h1.contains("placed-texture pages decommitted 400 MB now (900 MB ever, 50 MB recommitted, 4 faults)"),
            "{h1}"
        );

        let untracked = OwnerSnapshot {
            shared_commit: None,
            title: Some(TitleMemorySnapshot {
                tracks_reservations: false,
                tracked_total: None,
                heap: 200 * MIB,
                physical: 400 * MIB,
            }),
            allocator: None,
            wc_use: Some([100 * MIB, 1024 * MIB, 16 * MIB]),
            wc_demand: None,
            pager: None,
        };
        let c2 = format_commit_owners_line(untracked);
        assert!(c2.contains("shared commit not available"), "{c2}");
        assert!(c2.contains("reservations not tracked (LARP_TITLE_MEMORY=process; heap 200 MB, physical pages 400 MB)"), "{c2}");
        assert!(c2.contains("rust allocator (mimalloc) not available"), "{c2}");
        let h2 = format_heaps_and_arena_line(untracked);
        assert!(h2.contains("write-combined heap reserved 1024 MB (committed whole), handed out 100 MB"), "{h2}");
        assert!(h2.ends_with("; streamed arena not open"), "{h2}");

        // Tracked by the switch, and no walk of the reservations has
        // completed yet: the total is not available, the heap and the
        // physical pages still are, and the line does not name the other mode.
        let pending = OwnerSnapshot {
            title: Some(TitleMemorySnapshot {
                tracks_reservations: true,
                tracked_total: None,
                heap: 200 * MIB,
                physical: 400 * MIB,
            }),
            ..untracked
        };
        let c3 = format_commit_owners_line(pending);
        assert!(
            c3.contains(
                "title memory (xmem) total not available (LARP_TITLE_MEMORY=title, no complete walk of the \
                 reservations yet; heap 200 MB, physical pages 400 MB)"
            ),
            "{c3}"
        );
        assert!(!c3.contains("LARP_TITLE_MEMORY=process"), "{c3}");

        // Neither source: the line is still written and says so for both.
        let neither = OwnerSnapshot { wc_use: None, wc_demand: None, pager: None, ..untracked };
        assert_eq!(
            format_heaps_and_arena_line(neither),
            "  heaps and arena: write-combined heap not available; streamed arena not open"
        );
        // The arena alone: the heap is said as not available.
        let arena_only = OwnerSnapshot { wc_use: None, wc_demand: None, ..tracked };
        let h3 = format_heaps_and_arena_line(arena_only);
        assert!(
            h3.starts_with(
                "  heaps and arena: write-combined heap not available; streamed arena committed 2000 MB"
            ),
            "{h3}"
        );
    }

    #[test]
    fn address_space_classifier_splits_owners_by_precedence_and_detects_stacks() {
        let known = KnownRanges {
            arena: Some((0x1000_0000, 0x1040_0000)),
            wc_heaps: vec![(0x2000_0000, 0x2020_0000)],
            // Title reservations overlap arena and WC heap (as in real runs via XMemVirtualAlloc)
            // plus an exclusive range at 0x3000_0000..0x3010_0000.
            title_reservations: vec![
                (0x1000_0000, 0x1050_0000),
                (0x2000_0000, 0x2020_0000),
                (0x3000_0000, 0x3010_0000),
            ],
        };
        let mut acc = WalkAccumulator::new(&known);
        let regions = [
            // Spans arena (4 MiB) + title tail (1 MiB): must split without double counting.
            WalkRegion {
                base: 0x1000_0000,
                alloc_base: 0x1000_0000,
                size: 0x50_0000,
                committed: true,
                guard: false,
                kind: RegionKind::Private,
            },
            // Write-combined heap (2 MiB).
            WalkRegion {
                base: 0x2000_0000,
                alloc_base: 0x2000_0000,
                size: 0x20_0000,
                committed: true,
                guard: false,
                kind: RegionKind::Private,
            },
            // Image (1 MiB) and mapped file (3 MiB).
            WalkRegion {
                base: 0x4000_0000,
                alloc_base: 0x4000_0000,
                size: 0x10_0000,
                committed: true,
                guard: false,
                kind: RegionKind::Image,
            },
            WalkRegion {
                base: 0x5000_0000,
                alloc_base: 0x5000_0000,
                size: 0x30_0000,
                committed: true,
                guard: false,
                kind: RegionKind::Mapped,
            },
            // Thread stack: guard page followed by 1 MiB committed private under same AllocationBase.
            WalkRegion {
                base: 0x6000_0000,
                alloc_base: 0x6000_0000,
                size: 0x1000,
                committed: false,
                guard: true,
                kind: RegionKind::Private,
            },
            WalkRegion {
                base: 0x6000_1000,
                alloc_base: 0x6000_0000,
                size: 0x10_0000,
                committed: true,
                guard: false,
                kind: RegionKind::Private,
            },
            // Plain private allocation (2 MiB, no guard page -> OtherPrivate).
            WalkRegion {
                base: 0x7000_0000,
                alloc_base: 0x7000_0000,
                size: 0x20_0000,
                committed: true,
                guard: false,
                kind: RegionKind::Private,
            },
        ];
        for r in regions {
            acc.push(r, |s, e| Some(((e - s) / 2) as u64));
        }
        let summary = acc.finish();
        assert!(summary.resident_known);
        assert_eq!(summary.committed[Owner::StreamedArena as usize], 4 * MIB);
        assert_eq!(summary.committed[Owner::WriteCombinedHeap as usize], 2 * MIB);
        assert_eq!(summary.committed[Owner::TitleReservations as usize], MIB);
        assert_eq!(summary.committed[Owner::Images as usize], MIB);
        assert_eq!(summary.committed[Owner::MappedFiles as usize], 3 * MIB);
        assert_eq!(summary.committed[Owner::Stacks as usize], MIB);
        assert_eq!(summary.committed[Owner::OtherPrivate as usize], 2 * MIB);
        assert_eq!(summary.total_committed(), 14 * MIB);
        assert_eq!(summary.total_resident(), 7 * MIB);

        // If residency fails partway, resident_known flips false and the line says so.
        let mut acc2 = WalkAccumulator::new(&known);
        acc2.push(regions[0], |_, _| None);
        let s2 = acc2.finish();
        assert!(!s2.resident_known);
        assert_eq!(s2.total_resident(), 0);
        let line = format_address_space_line(&s2, 1.5);
        assert!(line.contains("resident not available"), "{line}");
    }

    /// A megabyte of free space, then two committed private megabytes, each
    /// its own allocation; nothing from 3 MiB on.
    fn region_at(addr: usize) -> Option<WalkRegion> {
        const STEP: usize = MIB as usize;
        let (base, committed) = match addr / STEP {
            0 => (0, false),
            1 => (STEP, true),
            2 => (2 * STEP, true),
            _ => return None,
        };
        Some(WalkRegion {
            base,
            alloc_base: base,
            size: STEP,
            committed,
            guard: false,
            kind: RegionKind::Private,
        })
    }

    #[test]
    fn a_walk_that_stops_early_is_incomplete_and_does_not_say_totals() {
        const STEP: usize = MIB as usize;
        let known =
            KnownRanges { arena: None, wc_heaps: Vec::new(), title_reservations: Vec::new() };
        let limit = 3 * STEP;
        let all_resident = |start: usize, end: usize| Some((end - start) as u64);

        // Every region answers: the walk is complete and its sums are totals.
        let whole = walk_regions(&known, limit, region_at, all_resident);
        assert!(whole.complete && whole.resident_known, "{whole:?}");
        assert_eq!(whole.regions, 2);
        assert_eq!((whole.total_committed(), whole.total_resident()), (2 * MIB, 2 * MIB));
        let line = format_address_space_line(&whole, 1.0);
        assert!(line.contains("total 2 MB committed (2 MB resident)"), "{line}");
        assert!(!line.contains("incomplete"), "{line}");

        // The query for the second committed region fails: the first one is
        // summed, and is said as a part and not as the total.
        let cut = walk_regions(
            &known,
            limit,
            |addr| region_at(addr).filter(|r| r.base != 2 * STEP),
            all_resident,
        );
        assert!(!cut.complete && cut.resident_known, "{cut:?}");
        assert_eq!((cut.regions, cut.total_committed()), (1, MIB));
        let line = format_address_space_line(&cut, 1.0);
        assert!(
            line.contains("walk incomplete, the part walked: 1 MB committed (1 MB resident)"),
            "{line}"
        );
        assert!(!line.contains("total"), "{line}");

        // A region that does not lead past the address asked for ends the
        // walk the same way.
        let stuck = walk_regions(
            &known,
            limit,
            |addr| {
                region_at(addr)
                    .map(|r| WalkRegion { size: if r.base == STEP { 0 } else { r.size }, ..r })
            },
            all_resident,
        );
        assert!(!stuck.complete, "{stuck:?}");
        assert_eq!(stuck.total_committed(), 0);

        // Residency alone fails: the walk is complete, so the committed sum
        // is still the total, and only the resident figures are missing.
        let no_residency = walk_regions(&known, limit, region_at, |_, _| None);
        assert!(no_residency.complete, "{no_residency:?}");
        assert!(!no_residency.resident_known, "{no_residency:?}");
        assert_eq!(no_residency.total_committed(), 2 * MIB);
        let line = format_address_space_line(&no_residency, 1.0);
        assert!(line.contains("total 2 MB committed (resident not available)"), "{line}");
    }

    #[test]
    fn live_address_space_walk_runs_on_this_process() {
        let summary = walk_address_space();
        // On Windows every region up to the highest application address
        // answers. Whether that holds under Wine is not known here; the line
        // says so there if it does not.
        if !crate::host::on_wine() {
            assert!(summary.complete, "{summary:?}");
        }
        assert!(summary.regions > 0, "{summary:?}");
        assert!(summary.total_committed() > 0, "{summary:?}");
        if summary.resident_known {
            assert!(
                summary.total_resident() <= summary.total_committed(),
                "resident {} cannot exceed committed {}",
                summary.total_resident(),
                summary.total_committed(),
            );
        }
        let line = format_address_space_line(&summary, 1.0);
        assert!(line.starts_with("  address space (LARP_LOG_MEMORY_MAP=1,"), "{line}");
    }
}
