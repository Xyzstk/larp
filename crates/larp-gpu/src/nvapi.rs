//! NVIDIA NVAPI CPU-Visible VRAM (CVV) heaps for cards without D3D12 GPU upload heaps.
//!
//! `D3D12_FEATURE_DATA_D3D12_OPTIONS16::GPUUploadHeapSupported` requires WDDM 3.2 (Windows 11 24H2)
//! on Ampere+ (RTX 30/40/50) and is always reported as `false` on Turing (RTX 20), even when the
//! PCIe BAR1 / Resizable BAR aperture exceeds 256 MiB. NVAPI CVV (`NvAPI_D3D12_CreateHeap2` with
//! `NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM = 1`, available since driver R465) provides an
//! independent CPU-visible VRAM path for those NVIDIA configurations.
//!
//! Opt-in via the F10 menu (`nvapi_cvv = on` in `settings.ini`, takes effect on next start) or
//! `LARP_CVV=1` (off by default; when off, `nvapi64.dll` is not loaded and default behaviour is
//! unchanged).
//!
//! A heap is only asked for while BAR1 has room for it ([`has_room`]), and one the driver put in
//! the PC's memory is given back ([`check_placed`]): it would be counted as the card's, and draws
//! would read it over the bus. The buffer is then upload memory, as without CVV. Both checks
//! follow those of Jadezor's changed VODKA 0.9.2 (`nvapi_cvv.rs`, GPL-3.0-or-later).

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_OUTOFMEMORY};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE, D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT, D3D12_HEAP_DESC,
    D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0,
    ID3D12Device, ID3D12Heap,
};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows::core::{GUID, Interface, PCSTR, w};

/// Function IDs from NVIDIA's `nvapi_interface.h`.
const ID_INITIALIZE: u32 = 0x0150_E828;
const ID_QUERY_CPU_VISIBLE_VIDMEM: u32 = 0x2632_2BC3;
const ID_CREATE_HEAP2: u32 = 0x924B_E9D6;

/// `NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM` from `nvapi.h`.
const NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM: u32 = 1;

/// Stock non-ReBAR RTX 20/30 cards report 200-256 MiB of CVV; only treat CVV as a
/// Resizable-BAR-class mapped VRAM pool when the aperture exceeds 256 MiB.
pub(crate) const MIN_EXPANDED_BAR_BYTES: u64 = 256 << 20;

/// BAR1 bytes left free, for the driver and for other programs.
const BAR_RESERVE: u64 = 32 << 20;

/// Heaps in a row that the driver put in the PC's memory after which none is asked for again.
const MISPLACED_MOST: u32 = 4;

/// Whether CVV was requested via `settings.ini` / F10 (`nvapi_cvv = on`) at boot.
static ASKED: AtomicBool = AtomicBool::new(false);

/// Live status line for the F10 settings menu.
static STATUS: Mutex<Option<String>> = Mutex::new(None);

/// Sets whether NVAPI CVV is requested for this run (called by `larp-hle::settings::load`
/// before D3D12 device initialization). Off by default.
pub fn ask(on: bool) {
    ASKED.store(on, Ordering::Relaxed);
}

/// Records the probed mapped-card-memory backend status for the F10 menu.
pub(crate) fn note_status(text: impl Into<String>) {
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = Some(text.into());
}

/// Current CVV status line shown in the F10 menu.
pub fn status() -> String {
    if let Some(s) = STATUS.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return s.clone();
    }
    if cvv_asked() {
        "enabled (awaiting GPU probe)".to_owned()
    } else {
        "off (default)".to_owned()
    }
}

/// `NV_HEAP_PARAMS_V1` from `nvapi.h`.
#[repr(C)]
struct NvHeapParams {
    version: u32,
    nv_heap_flags: u32,
}

/// `MAKE_NVAPI_VERSION(NV_HEAP_PARAMS_V1, 1)`.
const NV_HEAP_PARAMS_VER1: u32 = (size_of::<NvHeapParams>() as u32) | (1 << 16);

const _: () = assert!(size_of::<NvHeapParams>() == 8);
const _: () = assert!(NV_HEAP_PARAMS_VER1 == 0x0001_0008);

type QueryInterfaceFn = unsafe extern "C" fn(u32) -> *mut c_void;
type InitializeFn = unsafe extern "C" fn() -> i32;
type QueryCvvFn = unsafe extern "C" fn(*mut c_void, *mut u64, *mut u64) -> i32;
type CreateHeap2Fn =
    unsafe extern "C" fn(*mut c_void, *const D3D12_HEAP_DESC, *const NvHeapParams, *const GUID, *mut *mut c_void) -> i32;

struct NvApi {
    query_cvv: QueryCvvFn,
    create_heap2: CreateHeap2Fn,
}

fn parse_env_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "on" | "true" | "yes" => Some(true),
        "0" | "off" | "false" | "no" => Some(false),
        _ => None,
    }
}

fn cvv_asked() -> bool {
    if let Ok(v) = std::env::var("LARP_CVV")
        && let Some(parsed) = parse_env_bool(&v)
    {
        return parsed;
    }
    ASKED.load(Ordering::Relaxed)
}

/// Dynamically load `nvapi64.dll` from `System32`, initialise NVAPI once, and resolve the CVV
/// entry points. The module handle is intentionally kept loaded for the lifetime of the process.
fn api() -> Option<&'static NvApi> {
    static API: OnceLock<Option<NvApi>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: `LoadLibraryExW` with `LOAD_LIBRARY_SEARCH_SYSTEM32` and a NUL-terminated static
        // wide literal; `GetProcAddress` with a NUL-terminated ASCII literal. Function pointers are
        // checked for null before transmuting to the exact signatures published in `nvapi.h`.
        unsafe {
            let dll = LoadLibraryExW(w!("nvapi64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let qi_raw = GetProcAddress(dll, PCSTR::from_raw(c"nvapi_QueryInterface".as_ptr().cast()))?;
            let qi = std::mem::transmute::<unsafe extern "system" fn() -> isize, QueryInterfaceFn>(qi_raw);

            let init_raw = qi(ID_INITIALIZE);
            let query_raw = qi(ID_QUERY_CPU_VISIBLE_VIDMEM);
            let heap2_raw = qi(ID_CREATE_HEAP2);
            if init_raw.is_null() || query_raw.is_null() || heap2_raw.is_null() {
                tracing::warn!("nvapi64.dll is missing required CVV entry points");
                return None;
            }
            let init = std::mem::transmute::<*mut c_void, InitializeFn>(init_raw);
            let init_status = init();
            if init_status != 0 {
                tracing::warn!(status = init_status, "NvAPI_Initialize failed");
                return None;
            }
            Some(NvApi {
                query_cvv: std::mem::transmute::<*mut c_void, QueryCvvFn>(query_raw),
                create_heap2: std::mem::transmute::<*mut c_void, CreateHeap2Fn>(heap2_raw),
            })
        }
    })
    .as_ref()
}

/// Align a requested byte size up to D3D12's 64 KiB placement alignment (at least one alignment unit).
fn heap_size_bytes(size: u64) -> Option<u64> {
    let align = u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT);
    size.max(1).checked_next_multiple_of(align)
}

/// Whether a reported CVV total represents an expanded BAR1 aperture (> 256 MiB).
pub(crate) fn has_expanded_bar(total: u64) -> bool {
    total > MIN_EXPANDED_BAR_BYTES
}

/// Total bytes of NVAPI CPU-visible video memory reported for `device`, cached once per process.
/// Opt-in via F10 (`nvapi_cvv = on`) or `LARP_CVV=1`.
pub(crate) fn cpu_visible_vidmem(device: &ID3D12Device) -> Option<u64> {
    static TOTAL: OnceLock<Option<u64>> = OnceLock::new();
    *TOTAL.get_or_init(|| {
        if !cvv_asked() {
            return None;
        }
        let (total, free) = query_total(device)?;
        tracing::info!(
            total_mib = total >> 20,
            free_mib = free >> 20,
            "NVAPI CPU-visible vidmem"
        );
        Some(total)
    })
}

/// Total bytes of CPU-visible video memory (the BAR1 aperture) NVAPI reports
/// for `device`, whether or not `LARP_CVV` asked for CVV heaps. Read by
/// `larp gpu-report` only: it initialises NVAPI, but no NGX or FidelityFX
/// library is touched.
pub fn bar1_bytes(device: &ID3D12Device) -> Option<u64> {
    query_total(device).map(|(total, _)| total)
}

/// `NvAPI_D3D12_QueryCpuVisibleVidmem`: total and free CPU-visible bytes.
fn query_total(device: &ID3D12Device) -> Option<(u64, u64)> {
    let api = api()?;
    let mut total = 0u64;
    let mut free = 0u64;
    // SAFETY: `device.as_raw()` is a live `ID3D12Device` and `total`/`free` are valid writable
    // out-parameters matching `NvAPI_D3D12_QueryCpuVisibleVidmem`.
    let status = unsafe { (api.query_cvv)(device.as_raw(), &raw mut total, &raw mut free) };
    if status != 0 || total == 0 {
        tracing::warn!(status, total, "NvAPI_D3D12_QueryCpuVisibleVidmem unavailable");
        return None;
    }
    Some((total, free))
}

/// Bytes of heaps that may be made before NVAPI is asked for the free BAR1 again: an asking takes
/// some 0.2 ms, and making a small heap 0.8 ms (measured on an RTX 3070 Ti).
struct Allowance(AtomicU64);

impl Allowance {
    /// Whether BAR1 has room for `bytes`, taking them; `free` asks for the bytes free now.
    ///
    /// Half of what is free beyond [`BAR_RESERVE`] may go before the next asking, as other
    /// programs take from BAR1 as well.
    fn take(&self, bytes: u64, free: impl FnOnce() -> Option<u64>) -> bool {
        // Relaxed: a count of its own that no other memory is published by.
        if self.0.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| left.checked_sub(bytes)).is_ok() {
            return true;
        }
        let room = free().unwrap_or(0).saturating_sub(BAR_RESERVE);
        let fits = bytes <= room;
        self.0.store(if fits { (room / 2).saturating_sub(bytes) } else { 0 }, Ordering::Relaxed);
        fits
    }
}

static ALLOWANCE: Allowance = Allowance(AtomicU64::new(0));

/// Heaps in a row that were not in the card's memory ([`check_placed`]).
static MISPLACED: AtomicU32 = AtomicU32::new(0);

/// Whether no CVV heap is asked for again in this run ([`MISPLACED_MOST`]).
pub(crate) fn stopped() -> bool {
    MISPLACED.load(Ordering::Relaxed) >= MISPLACED_MOST
}

/// Whether BAR1 has room for a heap of `size` bytes, which are then taken from the allowance.
pub(crate) fn has_room(device: &ID3D12Device, size: u64) -> bool {
    let Some(bytes) = heap_size_bytes(size) else { return false };
    let fits = ALLOWANCE.take(bytes, || query_total(device).map(|(_, free)| free));
    if !fits {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::info!(
                bytes,
                reserve_mib = BAR_RESERVE >> 20,
                "NVAPI CVV: BAR1 has no room for a heap; such buffers stay in upload memory until it has"
            );
        });
    }
    fits
}

/// Whether the use of the PC's memory shared with the card, not that of the card's own, went up
/// by a heap of `bytes`: `before` and `after` are both, the card's first. Half the heap is
/// enough, as other threads make and free buffers meanwhile; figures that show neither say
/// nothing about it.
fn went_to_the_pc(bytes: u64, before: [u64; 2], after: [u64; 2]) -> bool {
    let rose = |i: usize| after[i].saturating_sub(before[i]) >= bytes.div_ceil(2);
    rose(1) && !rose(0)
}

/// Refuses a heap of `size` bytes that the driver put in the PC's memory. After
/// [`MISPLACED_MOST`] in a row CVV is [`stopped`].
pub(crate) fn check_placed(size: u64, before: Option<[u64; 2]>, after: Option<[u64; 2]>) -> windows::core::Result<()> {
    let bytes = heap_size_bytes(size).ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
    let (Some(before), Some(after)) = (before, after) else { return Ok(()) };
    if !went_to_the_pc(bytes, before, after) {
        MISPLACED.store(0, Ordering::Relaxed);
        return Ok(());
    }
    if MISPLACED.fetch_add(1, Ordering::Relaxed) + 1 == MISPLACED_MOST {
        tracing::warn!("NVAPI CVV is off for this run: the driver puts its heaps in the PC's memory");
        note_status("stopped: the driver put the memory in the PC's, not the card's");
    }
    Err(windows::core::Error::new(E_OUTOFMEMORY, "the CVV heap is in the PC's memory"))
}

/// Create a CPU-visible VRAM heap via `NvAPI_D3D12_CreateHeap2` (`CUSTOM` + `WRITE_COMBINE` + `L0`,
/// which honours `NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM` while permitting UAV + `COMMON`).
pub(crate) fn create_cpu_visible_heap(device: &ID3D12Device, size: u64) -> windows::core::Result<ID3D12Heap> {
    let api = api().ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    let bytes = heap_size_bytes(size).ok_or_else(|| windows::core::Error::from(E_INVALIDARG))?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: bytes,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_COMBINE,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        },
        Alignment: u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT),
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let params = NvHeapParams {
        version: NV_HEAP_PARAMS_VER1,
        nv_heap_flags: NV_D3D12_HEAP_FLAG_CPUVISIBLE_VIDMEM,
    };
    let iid = ID3D12Heap::IID;
    let mut raw: *mut c_void = std::ptr::null_mut();
    // SAFETY: `device.as_raw()` is a live `ID3D12Device`; `desc`, `params` and `iid` point to valid
    // structures for the duration of the call. On success (`status == 0` and non-null `raw`), NVAPI
    // returns an owning COM reference to `ID3D12Heap`, which `from_raw` adopts.
    let status = unsafe { (api.create_heap2)(device.as_raw(), &raw const desc, &raw const params, &raw const iid, &raw mut raw) };
    if status != 0 || raw.is_null() {
        tracing::warn!(status, bytes, "NvAPI_D3D12_CreateHeap2 failed");
        return Err(windows::core::Error::from(E_FAIL));
    }
    // SAFETY: `raw` is a non-null owning `ID3D12Heap` COM pointer returned by `CreateHeap2`.
    Ok(unsafe { ID3D12Heap::from_raw(raw) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_params_layout_and_version_match_nvapi() {
        assert_eq!(size_of::<NvHeapParams>(), 8);
        assert_eq!(NV_HEAP_PARAMS_VER1, 0x0001_0008);
    }

    #[test]
    fn expanded_bar_requires_more_than_256_mib() {
        assert!(!has_expanded_bar(0));
        assert!(!has_expanded_bar(200 << 20));
        assert!(!has_expanded_bar(256 << 20));
        assert!(has_expanded_bar((256 << 20) + 1));
        assert!(has_expanded_bar(16 << 30));
    }

    const MIB: u64 = 1 << 20;

    #[test]
    fn a_heap_needs_room_beyond_the_reserve() {
        let ask = |free: Option<u64>, bytes: u64| Allowance(AtomicU64::new(0)).take(bytes, || free);
        assert!(ask(Some(BAR_RESERVE + MIB), MIB));
        assert!(!ask(Some(BAR_RESERVE + MIB - 1), MIB));
        assert!(!ask(Some(MIB), MIB));
        assert!(!ask(Some(0), MIB));
        assert!(!ask(None, MIB), "a card that no longer answers");
    }

    /// The driver is asked again before what it said could have run out.
    #[test]
    fn free_bar1_is_asked_for_again_after_half_of_it() {
        let allowance = Allowance(AtomicU64::new(0));
        let asked = std::cell::Cell::new(0);
        let free = std::cell::Cell::new(BAR_RESERVE + 64 * MIB);
        let make = || {
            let fits = allowance.take(4 * MIB, || {
                asked.set(asked.get() + 1);
                Some(free.get())
            });
            if fits {
                free.set(free.get() - 4 * MIB);
            }
            fits
        };
        let mut made = 0;
        while make() {
            made += 1;
            assert!(free.get() >= BAR_RESERVE, "{made}");
        }
        assert_eq!(made, 16, "all of it but the reserve is used");
        assert!((3..=8).contains(&asked.get()), "{}", asked.get());
        // What is freed later is seen at the next asking.
        free.set(BAR_RESERVE + 4 * MIB);
        assert!(make());
    }

    #[test]
    fn only_a_heap_that_shows_in_the_pcs_memory_is_misplaced() {
        const HEAP: u64 = 4 * MIB;
        let before = [1000 * MIB, 200 * MIB];
        let after = |card: u64, pc: u64| [before[0] + card, before[1] + pc];
        assert!(went_to_the_pc(HEAP, before, after(0, HEAP)));
        assert!(!went_to_the_pc(HEAP, before, after(HEAP, 0)));
        // Another thread's upload buffer made meanwhile.
        assert!(!went_to_the_pc(HEAP, before, after(HEAP, HEAP)));
        // The figures have not moved yet, or something as large was freed.
        assert!(!went_to_the_pc(HEAP, before, before));
        assert!(!went_to_the_pc(HEAP, before, [before[0] - HEAP, before[1]]));
    }

    /// One test, as the count is the process's.
    #[test]
    fn a_driver_that_keeps_misplacing_heaps_is_not_asked_again() {
        let (before, pc, card) = (Some([0, 0]), Some([0, 4 * MIB]), Some([4 * MIB, 0]));
        for _ in 1..MISPLACED_MOST {
            assert!(check_placed(4 * MIB, before, pc).is_err());
        }
        assert!(check_placed(4 * MIB, before, card).is_ok(), "one on the card starts the count again");
        assert!(check_placed(4 * MIB, None, pc).is_ok(), "no figures, no verdict");
        for _ in 0..MISPLACED_MOST {
            assert!(!stopped());
            assert!(check_placed(4 * MIB, before, pc).is_err());
        }
        assert!(stopped());
        MISPLACED.store(0, Ordering::Relaxed);
    }

    /// The figures the checks go by, as a card and its driver give them: a CVV heap shows in the
    /// card's memory and in the free BAR1.
    #[test]
    #[ignore = "requires an NVIDIA card with a BAR1 over 256 MiB"]
    fn a_cvv_heap_shows_in_the_cards_memory_and_in_bar1() {
        const HEAP: u64 = 64 * MIB;
        let host = crate::host::host().expect("a D3D12 device");
        let used = || host.video_memory_groups().map(|[card, pc]| [card[1], pc[1]]).expect("DXGI's figures");
        let (total, free) = query_total(&host.device).expect("NVAPI's figures");
        assert!(has_expanded_bar(total));
        let before = used();
        let heap = create_cpu_visible_heap(&host.device, HEAP).expect("a heap");
        let after = used();
        let (_, left) = query_total(&host.device).expect("NVAPI's figures");
        assert!(!went_to_the_pc(HEAP, before, after), "{before:?} {after:?}");
        assert!(after[0] - before[0] >= HEAP, "{before:?} {after:?}");
        assert!(free - left >= HEAP, "{free} {left}");
        drop(heap);
    }

    #[test]
    fn heap_size_rounds_up_to_placement_alignment() {
        let align = u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT);
        assert_eq!(heap_size_bytes(0), Some(align));
        assert_eq!(heap_size_bytes(1), Some(align));
        assert_eq!(heap_size_bytes(4096), Some(align));
        assert_eq!(heap_size_bytes(align), Some(align));
        assert_eq!(heap_size_bytes(align + 1), Some(2 * align));
        assert_eq!(heap_size_bytes(u64::MAX), None);
    }

    #[test]
    fn env_bool_parses_standard_tokens() {
        assert_eq!(parse_env_bool("1"), Some(true));
        assert_eq!(parse_env_bool("on"), Some(true));
        assert_eq!(parse_env_bool("0"), Some(false));
        assert_eq!(parse_env_bool("off"), Some(false));
        assert_eq!(parse_env_bool(""), None);
    }
}
