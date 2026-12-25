//! Specular hit-distance inputs captured from the title's opaque reflection
//! spatial filter dispatch (`63381c3250b287fa`) for DLSS Ray Reconstruction.
//!
//! Live barrier tracing (`layouts_submitted`) showed that the title discards
//! both the hit-distance (`R16G16_FLOAT`) and owner (`R32_UINT`) textures back
//! to `D3D12_BARRIER_LAYOUT_UNDEFINED` at the end of the same command list
//! right after `SpatialFilter_Std` reads them in `LAYOUT_GENERIC_READ`. Because
//! of that discard, reading the title's textures later in `rr::gather` always
//! fails `classify_compute_read`. This module therefore snapshots both tiles
//! into an owned, refcount-guarded texture pool right after `SpatialFilter_Std`
//! executes using a small compute copy shader that reads the title's textures
//! as SRVs — the exact access `SpatialFilter_Std` just used — so no
//! `D3D12_TEXTURE_BARRIER` layout assumption is required on title resources.
//!
//! Routes are recorded onto the command list (`OnList`) and published into the
//! global submitted table only when that command list is actually submitted
//! (`submitted`). Inline conversions use only snapshots recorded earlier on
//! the same list; Prelude conversions select a submitted snapshot inside
//! `rr::settle` at submission time.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R32G8X24_TYPELESS,
    DXGI_SAMPLE_DESC,
};
use windows::core::Interface;

use crate::resource::HeldTexture;

/// Compute shader hash for the title's opaque reflection spatial filter
/// (`SpatialFilter_Std` in `indirect.rs`).
///
/// Bindings and live GPU readback observations (`vice-city-downtown-1`,
/// `frame=3000`, `984x552` half-res grid for `1968x1104` render, `45,765` /
/// `543,168` = `8.43%` traced pixels):
/// - root table 0, dword 752: scene depth (`R32G8X24_TYPELESS`, matching key only)
/// - root table 1, dword 16: reflection hit texture (`R16G16_FLOAT`):
///   - `.x`: consistent with world-space meters (`p05=0.3433`, `p25=0.8345`,
///     `p50=2.1992`, `p75=108.9375`, `p95=197.1250`, `p99=328.0`, `max=1882.0`;
///     0 NaN/Inf across all 45,765 traced pixels; adjacent texels vary smoothly
///     e.g. `288.25 -> 288.0 -> 287.5`, `193.25 -> 192.625 -> 192.0`). The sole
///     negative value observed is exact `-1.0` (`895` traced pixels), which is
///     the ray-miss sentinel.
///   - `.y`: secondary filter/variance term (`+inf` `0x7C00` on `43,317 / 45,765`
///     traced pixels, finite values `0.0232..65504.0`); NOT a hit distance.
/// - root table 1, dword 32: packed owner map (`R32_UINT`):
///   - `0xFFFFFFFF`: empty/unwritten pixel (`439,374` px; 100% have `hit=(0, 0)`).
///   - bit 29 (`0x20000000`): untraced/non-primary class when set (`58,029`
///     non-`0xFFFFFFFF` pixels carry `0xA...` prefix: `fin=58,029`, `neg=2,723`
///     `-1.0`, `zero=0`, `pos=55,306`, `p05=0.32`, `p50=12.45`, `p95=53.63`,
///     `max=1040.0`); cleared (`0`) on traced primary reflections (`45,765` px).
///   - bits 24..25: 2x2 half-resolution owner subpixel offset; uniformly
///     distributed across traced pixels (`{0: 11405, 1: 11378, 2: 11576, 3: 11406}`).
pub(crate) const SPATIAL_FILTER_HASH: &str = "63381c3250b287fa";

/// Micro compute shader copying reflection hit (`R16G16_FLOAT`) and owner
/// (`R32_UINT`) SRVs into owned UAV snapshots without touching source layouts.
const COPY_HLSL: &str = r#"
Texture2D<float2> hit_in : register(t0);
Texture2D<uint> owner_in : register(t1);
RWTexture2D<float2> hit_out : register(u0);
RWTexture2D<uint> owner_out : register(u1);

cbuffer Params : register(b0)
{
    uint width;
    uint height;
};

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x >= width || tid.y >= height)
    {
        return;
    }
    int3 p = int3(tid.xy, 0);
    hit_out[tid.xy] = hit_in.Load(p);
    owner_out[tid.xy] = owner_in.Load(p);
}
"#;

const COPY_GROUP: u32 = 8;
const COPY_SRVS: usize = 2;
const COPY_UAVS: usize = 2;
const COPY_VIEWS: usize = COPY_SRVS + COPY_UAVS;
const COPY_RING: usize = 64;

/// Maximum tracked submitted reflection tile routes before rejecting new entries.
const MAX_ROUTES: usize = 16;

/// Maximum owned snapshot texture pairs kept simultaneously. A slot is only
/// reused when `Arc::strong_count == 1` (no command list or route retains it).
const MAX_SNAPSHOT_SLOTS: usize = 8;

/// Maximum age in frames before a recorded route is pruned from the table.
const MAX_AGE_FRAMES: u64 = 8;

const FORMAT_HIT_DISTANCE: u32 = DXGI_FORMAT_R16G16_FLOAT.0 as u32;
const FORMAT_OWNERS: u32 = DXGI_FORMAT_R32_UINT.0 as u32;
const FORMAT_DEPTH: u32 = DXGI_FORMAT_R32G8X24_TYPELESS.0 as u32;

/// Owned snapshot texture pair retained by `Arc` until every referencing
/// command list completes on the GPU.
pub(super) struct SnapshotPair {
    pub(super) grid: [u32; 2],
    pub(super) textures: [ID3D12Resource; 2],
}

impl std::fmt::Debug for SnapshotPair {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SnapshotPair")
            .field("grid", &self.grid)
            .finish_non_exhaustive()
    }
}

struct CopyPipeline {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    cpu_start: usize,
    gpu_start: u64,
    step: usize,
    tokens: Mutex<Vec<Arc<()>>>,
}

impl CopyPipeline {
    fn acquire_slot(&self) -> Option<(usize, Arc<()>)> {
        let tokens = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
        let idx = tokens.iter().position(|t| Arc::strong_count(t) == 1)?;
        // Pair with the `Release` decrement when the previous list dropped its clone.
        std::sync::atomic::fence(Acquire);
        Some((idx, Arc::clone(&tokens[idx])))
    }
}

static COPY_PIPE: OnceLock<Option<CopyPipeline>> = OnceLock::new();

fn copy_pipeline(device: &ID3D12Device) -> Option<&'static CopyPipeline> {
    COPY_PIPE
        .get_or_init(|| make_copy_pipeline(device, COPY_HLSL))
        .as_ref()
}

fn make_copy_pipeline(device: &ID3D12Device, shader: &str) -> Option<CopyPipeline> {
    let code = crate::host::compile(
        shader,
        windows::core::s!("main"),
        windows::core::s!("cs_5_1"),
    )
    .map_err(|e| {
        tracing::warn!("ray reconstruction: snapshot copy shader did not compile: {e}");
    })
    .ok()?;
    let ranges = [
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: COPY_SRVS as u32,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 0,
        },
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
            NumDescriptors: COPY_UAVS as u32,
            BaseShaderRegister: 0,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: COPY_SRVS as u32,
        },
    ];
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 2,
                },
            },
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: ranges.len() as u32,
                    pDescriptorRanges: ranges.as_ptr(),
                },
            },
        },
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    // SAFETY: descriptors point at live stack arrays; shader bytecode stays
    // valid through `CreateComputePipelineState`.
    unsafe {
        let mut blob = None;
        let mut err = None;
        D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut err))
            .ok()?;
        let blob = blob?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).ok()?;
        let pipeline: ID3D12PipelineState = device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            })
            .ok()?;
        let heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: (COPY_RING * COPY_VIEWS) as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .ok()?;
        crate::host::name(&heap, || "Ray Reconstruction hit snapshot views".to_owned());
        let cpu_start = heap.GetCPUDescriptorHandleForHeapStart().ptr;
        let gpu_start = heap.GetGPUDescriptorHandleForHeapStart().ptr;
        let step = device.GetDescriptorHandleIncrementSize(kind) as usize;
        let tokens = (0..COPY_RING).map(|_| Arc::new(())).collect();
        Some(CopyPipeline {
            root,
            pipeline,
            heap,
            cpu_start,
            gpu_start,
            step,
            tokens: Mutex::new(tokens),
        })
    }
}

/// One recorded reflection tile route keyed by host identity and size,
/// carrying an `Arc<SnapshotPair>` recorded before the title discards the source.
#[derive(Clone, Debug)]
pub(crate) struct Route {
    distance_host: usize,
    owners_host: usize,
    depth_host: usize,
    grid: [u32; 2],
    render: [u32; 2],
    last_frame: u64,
    generation: u64,
    snapshot: Option<Arc<SnapshotPair>>,
}

/// Submitted reflection routes plus a monotonic watermark for frames that
/// expired or were evicted whole, so delayed arrivals cannot resurrect a
/// partial ambiguity set.
struct RouteTable {
    entries: VecDeque<Route>,
    closed_through: Option<u64>,
}

impl RouteTable {
    const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            closed_through: None,
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.closed_through = None;
    }

    fn close_through(&mut self, frame: u64) {
        self.closed_through = Some(self.closed_through.map_or(frame, |cur| cur.max(frame)));
    }

    fn is_closed(&self, frame: u64) -> bool {
        self.closed_through.is_some_and(|closed| frame <= closed)
    }

    fn prune_older_than(&mut self, now: u64) {
        let Some(cutoff) = now.checked_sub(MAX_AGE_FRAMES) else {
            return;
        };
        let before = self.entries.len();
        self.entries.retain(|r| r.last_frame > cutoff);
        if self.entries.len() < before {
            self.close_through(cutoff);
        }
    }
}

/// Live owned hit-distance and ownership-map snapshot textures ready for guide conversion.
pub(super) struct HitTile {
    pub(super) pair: Arc<SnapshotPair>,
    pub(super) grid: [u32; 2],
    pub(super) half_res: bool,
}

static SUBMITTED_ROUTES: Mutex<RouteTable> = Mutex::new(RouteTable::new());
static SNAPSHOTS: Mutex<Vec<SnapshotSlot<SnapshotPair>>> = Mutex::new(Vec::new());
static LAST_NOTED: Mutex<Option<([u32; 2], u64)>> = Mutex::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static LOGGED_FIRST_NOTE: AtomicBool = AtomicBool::new(false);
static LOGGED_FIRST_TAKE: AtomicBool = AtomicBool::new(false);
static LOGGED_POOL_FULL: AtomicBool = AtomicBool::new(false);
static LOGGED_ALLOC_FAIL: AtomicBool = AtomicBool::new(false);

fn submitted_routes() -> std::sync::MutexGuard<'static, RouteTable> {
    SUBMITTED_ROUTES.lock().unwrap_or_else(|e| e.into_inner())
}

fn snapshots() -> std::sync::MutexGuard<'static, Vec<SnapshotSlot<SnapshotPair>>> {
    SNAPSHOTS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Returns whether `grid` is either full `render` resolution or half-resolution
/// rounded up (`div_ceil(2)`).
fn grid_matches_render(grid: [u32; 2], render: [u32; 2]) -> Option<bool> {
    if grid[0] == 0 || grid[1] == 0 || render[0] == 0 || render[1] == 0 {
        return None;
    }
    if grid == render {
        Some(false)
    } else if grid == [render[0].div_ceil(2), render[1].div_ceil(2)] {
        Some(true)
    } else {
        None
    }
}

/// Checks whether a live `HeldTexture` matches the single-sample, single-mip
/// 2D layout and expected format required for reflection hit-distance sampling.
fn matches_texture(tex: &HeldTexture, format: u32) -> bool {
    // SAFETY: `tex.resource` is a live COM handle kept alive by `HeldTexture`.
    let desc = unsafe { tex.resource.GetDesc() };
    !tex.deny_shader_resource
        && tex.width > 0
        && tex.height > 0
        && desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.MipLevels == 1
        && desc.SampleDesc.Count == 1
        && tex.allows_srv_format(format)
}

/// Checks whether a live depth `HeldTexture` matches single-sample 2D
/// `R32G8X24_TYPELESS`. Used only as a matching key, never bound or transitioned.
fn matches_depth_key(tex: &HeldTexture) -> bool {
    // SAFETY: `tex.resource` is a live COM handle kept alive by `HeldTexture`.
    let desc = unsafe { tex.resource.GetDesc() };
    tex.width > 0
        && tex.height > 0
        && desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.SampleDesc.Count == 1
        && tex.format == FORMAT_DEPTH
}

pub(super) fn create_snapshot_texture(
    device: &ID3D12Device,
    grid: [u32; 2],
    format: DXGI_FORMAT,
    label: &str,
) -> Option<ID3D12Resource> {
    let mut resource: Option<ID3D12Resource> = None;
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(grid[0]),
        Height: grid[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    // SAFETY: complete default-heap texture descriptor; initial state matches
    // the resting state expected by `rr::convert` and the copy bracket below.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                None,
                &mut resource,
            )
            .ok()?;
    }
    let resource = resource?;
    // The shared reflection/water factory tags each newly committed object
    // once, so cache/list/route references all keep its accounting alive.
    crate::hostmem::committed_on_device(crate::hostmem::Pool::RayReconstruction, &heap, &resource, device);
    crate::host::name(&resource, || format!("{label} {}x{}", grid[0], grid[1]));
    Some(resource)
}

enum SnapshotSlotAction<T> {
    Reuse(Arc<T>),
    Allocate,
    Full,
}

/// One retained pair. A sole-cache-owner observation ages until checkout;
/// no recording, submitted route or conversion can acquire an idle pair
/// without the pool mutex.
struct SnapshotSlot<T> {
    pair: Arc<T>,
    idle_since: Option<u64>,
}

impl<T> SnapshotSlot<T> {
    fn new(pair: Arc<T>) -> Self {
        Self { pair, idle_since: None }
    }

    fn idle(&self) -> bool {
        Arc::strong_count(&self.pair) == 1
    }
}

/// Locked selection and capacity decision shared by [`acquire_snapshot`] and
/// unit tests: extracts idle mismatched-grid entries for off-lock drop,
/// reuses an idle matching slot (`Arc::strong_count == 1`), or reports full.
fn select_snapshot_slot<T>(
    pool: &mut Vec<SnapshotSlot<T>>,
    grid: [u32; 2],
    cap: usize,
    grid_of: impl Fn(&T) -> [u32; 2],
) -> (SnapshotSlotAction<T>, Vec<SnapshotSlot<T>>) {
    let mismatched = pool.extract_if(.., |slot| grid_of(&slot.pair) != grid && slot.idle()).collect();
    let action = if let Some(slot) = pool
        .iter_mut()
        .find(|slot| grid_of(&slot.pair) == grid && slot.idle())
    {
        slot.idle_since = None;
        SnapshotSlotAction::Reuse(Arc::clone(&slot.pair))
    } else if pool.len() >= cap {
        SnapshotSlotAction::Full
    } else {
        SnapshotSlotAction::Allocate
    };
    (action, mismatched)
}

const SNAPSHOT_IDLE_MS: u64 = 5000;

fn snapshot_logical_bytes(grid: [u32; 2]) -> u64 {
    // Two 4-byte formats: R16G16_FLOAT and R32_UINT, single plane and mip.
    // Budget bound only, not the driver's actual allocation size.
    (u64::from(grid[0]) * u64::from(grid[1])).saturating_mul(8)
}

fn snapshot_trim_debt(figures: Option<crate::cardmem::Figures>) -> u64 {
    figures
        .filter(|f| f.budget != 0 && f.budget < crate::cardmem::SMALL_CARD)
        .map_or(0, |f| f.used.saturating_sub(f.target()))
}

fn trim_snapshot_slots<T>(
    pool: &Mutex<Vec<SnapshotSlot<T>>>,
    now: u64,
    mut debt: u64,
    grid_of: impl Fn(&T) -> [u32; 2],
) -> u64 {
    let Ok(mut slots) = pool.try_lock() else { return 0 };
    let mut bytes = 0u64;
    let released: Vec<_> = slots.extract_if(.., |slot| {
        if !slot.idle() {
            slot.idle_since = None;
            return false;
        }
        let since = *slot.idle_since.get_or_insert(now);
        if debt == 0 || now.saturating_sub(since) < SNAPSHOT_IDLE_MS {
            return false;
        }
        let size = snapshot_logical_bytes(grid_of(&slot.pair));
        bytes = bytes.saturating_add(size);
        debt = debt.saturating_sub(size);
        true
    }).collect();
    drop(slots);
    drop(released);
    bytes
}

/// On the existing host sweep, release only aged sole-cache-owned hit/owner
/// snapshots under known positive local debt. Submitted and recorded routes,
/// their frame watermark and the separate water pool are untouched.
pub(crate) fn reclaim_idle_snapshots(now: u64) {
    static ON: OnceLock<bool> = OnceLock::new();
    if !*ON.get_or_init(|| larp_core::switch::asked("LARP_RR_HIT_IDLE_TRIM").unwrap_or(false)) {
        return;
    }
    let bytes = trim_snapshot_slots(&SNAPSHOTS, now, snapshot_trim_debt(crate::cardmem::last_figures()), |p| p.grid);
    if bytes != 0 {
        // At a level the release log keeps: how often this line comes is how often they are made again.
        tracing::info!(
            mib = bytes >> 20,
            "ray reconstruction: idle reflection hit snapshots let go, the card holds more than its target"
        );
    }
}

/// Acquires or creates a snapshot entry in `pool_lock`, keeping `make` outside
/// the mutex and rechecking `generation` and `cap` after re-locking.
#[allow(clippy::too_many_arguments)]
fn acquire_snapshot_with<T>(
    pool_lock: &Mutex<Vec<SnapshotSlot<T>>>,
    generation: &AtomicU64,
    grid: [u32; 2],
    epoch: u64,
    cap: usize,
    grid_of: impl Fn(&T) -> [u32; 2],
    make: impl FnOnce() -> Option<T>,
    on_full: impl FnOnce(),
) -> Option<Arc<T>> {
    let (selected, mismatched) = {
        let mut pool = pool_lock.lock().unwrap_or_else(|e| e.into_inner());
        // A recorder may have crossed a reset before taking the lock. Selection
        // can both reuse and retire idle pairs belonging to the new generation.
        if generation.load(Acquire) != epoch {
            return None;
        }
        select_snapshot_slot(&mut pool, grid, cap, &grid_of)
    };
    drop(mismatched);
    match selected {
        SnapshotSlotAction::Reuse(item) => return Some(item),
        SnapshotSlotAction::Full => {
            on_full();
            return None;
        }
        SnapshotSlotAction::Allocate => {}
    }
    let created = Arc::new(make()?);
    let mut pool = pool_lock.lock().unwrap_or_else(|e| e.into_inner());
    if generation.load(Acquire) != epoch || pool.len() >= cap {
        return None;
    }
    pool.push(SnapshotSlot::new(Arc::clone(&created)));
    Some(created)
}

fn acquire_snapshot(
    device: &ID3D12Device,
    grid: [u32; 2],
    epoch: u64,
) -> Option<Arc<SnapshotPair>> {
    acquire_snapshot_with(
        &SNAPSHOTS,
        &GENERATION,
        grid,
        epoch,
        MAX_SNAPSHOT_SLOTS,
        |p| p.grid,
        || {
            let dist = create_snapshot_texture(
                device,
                grid,
                DXGI_FORMAT_R16G16_FLOAT,
                "Ray Reconstruction hit-distance snapshot",
            );
            let owners = dist.as_ref().and_then(|_| {
                create_snapshot_texture(
                    device,
                    grid,
                    DXGI_FORMAT_R32_UINT,
                    "Ray Reconstruction hit-owner snapshot",
                )
            });
            let (Some(dist), Some(owners)) = (dist, owners) else {
                if !LOGGED_ALLOC_FAIL.swap(true, Relaxed) {
                    tracing::warn!(
                        grid = format_args!("{}x{}", grid[0], grid[1]),
                        "ray reconstruction: failed to allocate reflection hit snapshot textures (said once)"
                    );
                }
                return None;
            };
            Some(SnapshotPair {
                grid,
                textures: [dist, owners],
            })
        },
        || {
            if !LOGGED_POOL_FULL.swap(true, Relaxed) {
                tracing::warn!(
                    cap = MAX_SNAPSHOT_SLOTS,
                    "ray reconstruction: reflection hit snapshot pool is full (said once)"
                );
            }
        },
    )
}

/// Drops all submitted reflection tile routes and owned snapshot textures
/// (called when RR turns off, resizes, or resets). In-flight command lists
/// retain their own `Arc<SnapshotPair>` handles via `list.hold`.
pub(super) fn forget() {
    let mut table = submitted_routes();
    GENERATION.fetch_add(1, Release);
    table.clear();
    drop(table);
    let old = std::mem::take(&mut *snapshots());
    drop(old);
    *LAST_NOTED.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Releases submitted routes older than `MAX_AGE_FRAMES` relative to `frame`
/// without ever dropping newer frames, and advances `closed_through` on expiry.
fn prune_stale_submitted(frame: u64) {
    submitted_routes().prune_older_than(frame);
}

/// Inserts or refreshes a validated route entry in LRU order. Separated for
/// unit testing.
fn insert_route(table: &mut RouteTable, route: Route) {
    if table.is_closed(route.last_frame) {
        return;
    }
    let high = table
        .entries
        .iter()
        .map(|r| r.last_frame)
        .max()
        .unwrap_or(route.last_frame)
        .max(route.last_frame);
    table.prune_older_than(high);
    if high.saturating_sub(route.last_frame) >= MAX_AGE_FRAMES {
        table.close_through(route.last_frame);
        return;
    }
    // Keep an older frame's key for ambiguity checks, but release its
    // superseded snapshot so the bounded pool can reuse it. A late submission
    // must not drop a newer frame's snapshot.
    let mut route = route;
    table.entries.retain_mut(|r| {
        if r.distance_host != route.distance_host
            || r.owners_host != route.owners_host
            || r.depth_host != route.depth_host
            || r.grid != route.grid
            || r.render != route.render
        {
            return true;
        }
        match r.last_frame.cmp(&route.last_frame) {
            std::cmp::Ordering::Equal => return false,
            std::cmp::Ordering::Less => r.snapshot = None,
            std::cmp::Ordering::Greater => route.snapshot = None,
        }
        true
    });
    if table.entries.len() >= MAX_ROUTES {
        // Evict a whole oldest frame (including the incoming frame in the minimum
        // so a delayed arrival older than all resident frames closes itself
        // instead of evicting a newer valid frame).
        let oldest = table
            .entries
            .iter()
            .map(|r| r.last_frame)
            .fold(route.last_frame, u64::min);
        table.entries.retain(|r| r.last_frame != oldest);
        table.close_through(oldest);
        if table.is_closed(route.last_frame) {
            return;
        }
    }
    table.entries.push_back(route);
}

/// Publishes routes recorded on a command list when that list is actually
/// submitted (`host.rs::submit_locked`).
pub(crate) fn submitted(routes_on_list: &[Route]) {
    if !crate::rr::active() || routes_on_list.is_empty() {
        return;
    }
    let mut table = submitted_routes();
    let epoch = GENERATION.load(Acquire);
    for route in routes_on_list {
        if route.generation == epoch {
            insert_route(&mut table, route.clone());
        }
    }
}

/// Returns whether a fresh submitted or recently recorded route exists for
/// `render` (used at Prelude record time to reserve `hit_guide`; `rr::settle`
/// still selects strictly from submitted exact-frame routes).
pub(super) fn has_route_for(render: [u32; 2], frame: u64) -> bool {
    if submitted_routes()
        .entries
        .iter()
        .any(|r| r.render == render && frame.abs_diff(r.last_frame) < MAX_AGE_FRAMES)
    {
        return true;
    }
    LAST_NOTED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .is_some_and(|(r, f)| r == render && frame.abs_diff(f) < MAX_AGE_FRAMES)
}

/// Selects the exact-frame route matching `render` (and `depth_host` when
/// known) from `entries`. Fails closed (`None`) if more than one distinct
/// route or depth surface exists for `frame`.
fn select_from_iter<'a>(
    entries: impl Iterator<Item = &'a Route>,
    frame: u64,
    render: [u32; 2],
    depth_host: Option<usize>,
) -> Option<Route> {
    let mut best: Option<&'a Route> = None;
    for r in entries {
        if r.render != render || r.last_frame != frame {
            continue;
        }
        if let Some(depth) = depth_host
            && r.depth_host != depth
        {
            continue;
        }
        match best {
            None => best = Some(r),
            Some(prev) => {
                if r.depth_host != prev.depth_host
                    || r.distance_host != prev.distance_host
                    || r.owners_host != prev.owners_host
                {
                    return None;
                }
                best = Some(r);
            }
        }
    }
    best.cloned()
}

/// Selects the exact-frame route matching `render` (and `depth_host` when
/// known). Fails closed (`None`) if the frame is closed or if more than one
/// distinct route or depth surface exists for `frame`.
fn select_route(
    table: &RouteTable,
    frame: u64,
    render: [u32; 2],
    depth_host: Option<usize>,
) -> Option<Route> {
    if table.is_closed(frame) {
        return None;
    }
    select_from_iter(table.entries.iter(), frame, render, depth_host)
}

fn route_to_tile(route: Route, frame: u64, place: &'static str) -> Option<HitTile> {
    let half_res = grid_matches_render(route.grid, route.render)?;
    let pair = route.snapshot?;
    if !LOGGED_FIRST_TAKE.swap(true, Relaxed) {
        tracing::info!(
            grid = format_args!("{}x{}", route.grid[0], route.grid[1]),
            render = format_args!("{}x{}", route.render[0], route.render[1]),
            half_res,
            frame,
            place,
            "ray reconstruction: DLSSD.SpecularHitDistance bound from reflection snapshot"
        );
    }
    Some(HitTile {
        pair,
        grid: route.grid,
        half_res,
    })
}

/// Selects an exact-frame reflection tile recorded earlier on the same list
/// (for `Place::Inline`), ignoring routes recorded before `forget()`.
pub(super) fn take_from_slice(
    routes_on_list: &[Route],
    frame: u64,
    render: [u32; 2],
    depth_host: Option<usize>,
) -> Option<HitTile> {
    let epoch = GENERATION.load(Acquire);
    let route = select_from_iter(
        routes_on_list.iter().filter(|r| r.generation == epoch),
        frame,
        render,
        depth_host,
    )?;
    route_to_tile(route, frame, "inline")
}

/// Selects an exact-frame submitted reflection tile inside `rr::settle`
/// (for `Place::Prelude`).
pub(super) fn take_submitted(
    frame: u64,
    render: [u32; 2],
    depth_host: Option<usize>,
) -> Option<HitTile> {
    let route = select_route(&submitted_routes(), frame, render, depth_host)?;
    route_to_tile(route, frame, "prelude")
}

/// Snapshots the reflection tile resources bound by `63381c3250b287fa` into
/// owned UAV textures via a small compute copy shader before the title
/// discards them to `LAYOUT_UNDEFINED`.
///
/// Returns `Some(route)` only when the copy dispatch was recorded; the caller
/// must store it on `list.rr` (not publish globally) and call
/// `state.after_foreign(list)`.
pub(crate) fn note(
    list: &crate::host::HostList,
    distance_title: usize,
    owners_title: usize,
    depth_title: usize,
    frame: u64,
) -> Option<Route> {
    let distance = crate::resource::held_texture(distance_title)?;
    let owners = crate::resource::held_texture(owners_title)?;
    let depth = crate::resource::held_texture(depth_title)?;
    if !matches_texture(&distance, FORMAT_HIT_DISTANCE)
        || !matches_texture(&owners, FORMAT_OWNERS)
        || !matches_depth_key(&depth)
    {
        return None;
    }
    let grid = [distance.width, distance.height];
    if [owners.width, owners.height] != grid {
        return None;
    }
    // Note: `render` is taken from the full depth texture dimensions; if dynamic
    // resolution ever renders into a sub-rect of a larger depth texture, routes
    // will not match the upscaler render size and this input fails safe to None.
    let render = [depth.width, depth.height];
    let half_res = grid_matches_render(grid, render)?;
    let epoch = GENERATION.load(Acquire);
    prune_stale_submitted(frame);
    let pair = record_snapshot(list, &distance, &owners, None, |device| {
        acquire_snapshot(device, grid, epoch)
    })?;

    {
        let mut last = LAST_NOTED.lock().unwrap_or_else(|e| e.into_inner());
        if GENERATION.load(Acquire) == epoch {
            let update = match *last {
                Some((r, f)) if r == render => frame >= f,
                _ => true,
            };
            if update {
                *last = Some((render, frame));
            }
        }
    }
    if !LOGGED_FIRST_NOTE.swap(true, Relaxed) {
        tracing::info!(
            grid = format_args!("{}x{}", grid[0], grid[1]),
            render = format_args!("{}x{}", render[0], render[1]),
            half_res,
            frame,
            "ray reconstruction: opaque reflection hit-distance tile snapshotted"
        );
    }
    Some(Route {
        distance_host: distance.resource.as_raw() as usize,
        owners_host: owners.resource.as_raw() as usize,
        depth_host: depth.resource.as_raw() as usize,
        grid,
        render,
        last_frame: frame,
        generation: epoch,
        snapshot: Some(pair),
    })
}

/// Both prepasses leave two readable SRVs. Water depth is widened to R32_FLOAT.
pub(super) fn record_snapshot(
    list: &crate::host::HostList,
    distance: &HeldTexture,
    owners: &HeldTexture,
    water_depth: Option<DXGI_FORMAT>,
    acquire: impl FnOnce(&ID3D12Device) -> Option<Arc<SnapshotPair>>,
) -> Option<Arc<SnapshotPair>> {
    let (formats, pair_depth) = match water_depth {
        Some(view) => ([super::water::SURFACE, view], super::water::DEPTH),
        None => ([DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_UINT], DXGI_FORMAT_R32_UINT),
    };
    let list7 = list.list.cast::<ID3D12GraphicsCommandList7>().ok()?;
    let host = crate::host::host()?;
    let pipe = if water_depth.is_some() {
        static WATER_PIPE: OnceLock<Option<CopyPipeline>> = OnceLock::new();
        WATER_PIPE.get_or_init(|| make_copy_pipeline(&host.device, super::water::COPY)).as_ref()?
    } else {
        copy_pipeline(&host.device)?
    };
    let (slot_idx, slot_token) = pipe.acquire_slot()?;
    // A cached pipeline failure or a busy slot must not allocate textures.
    let pair = acquire(&host.device)?;
    let grid = pair.grid;
    let [snap_dist, snap_own] = &pair.textures;

    let dist_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: formats[0],
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                ..Default::default()
            },
        },
    };
    let own_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: formats[1],
        ..dist_srv
    };
    let dist_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: formats[0],
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV {
                MipSlice: 0,
                PlaneSlice: 0,
            },
        },
    };
    let own_uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: pair_depth,
        ..dist_uav
    };
    let base_cpu = pipe.cpu_start + slot_idx * COPY_VIEWS * pipe.step;
    let base_gpu = D3D12_GPU_DESCRIPTOR_HANDLE {
        ptr: pipe.gpu_start + (slot_idx * COPY_VIEWS * pipe.step) as u64,
    };
    let cpu = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: base_cpu + i * pipe.step,
    };
    let to_uav = [
        crate::host::transition(
            snap_dist,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        ),
        crate::host::transition(
            snap_own,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        ),
    ];
    let to_srv = [
        crate::host::transition(
            snap_dist,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        ),
        crate::host::transition(
            snap_own,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        ),
    ];
    // Order the copy dispatch's SRV reads against any subsequent title barrier
    // or discard without naming a layout on the title's textures.
    let global_after = [D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_ALL,
        AccessBefore: D3D12_BARRIER_ACCESS_NO_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_NO_ACCESS,
    }];
    let global_group = [D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: global_after.len() as u32,
        Anonymous: D3D12_BARRIER_GROUP_0 {
            pGlobalBarriers: global_after.as_ptr(),
        },
    }];
    let params = grid;
    // SAFETY: `list` is open on a graphics queue; `distance` and `owners` are
    // live and already readable as SRVs at the intercepted dispatch;
    // `snap_dist` and `snap_own` are owned UAV textures resting in
    // `NON_PIXEL_SHADER_RESOURCE`. `slot_token` and `pair` are held on `list`
    // until GPU completion. `to_uav`/`to_srv` borrow pointers via
    // `crate::host::transition` and must not be dropped.
    unsafe {
        host.device
            .CreateShaderResourceView(Some(&distance.resource), Some(&dist_srv), cpu(0));
        host.device
            .CreateShaderResourceView(Some(&owners.resource), Some(&own_srv), cpu(1));
        host.device.CreateUnorderedAccessView(
            Some(snap_dist),
            None::<&ID3D12Resource>,
            Some(&dist_uav),
            cpu(2),
        );
        host.device.CreateUnorderedAccessView(
            Some(snap_own),
            None::<&ID3D12Resource>,
            Some(&own_uav),
            cpu(3),
        );
        crate::barriers::flush_lazy(list);
        list.list.ResourceBarrier(&to_uav);
        list.list.SetDescriptorHeaps(&[Some(pipe.heap.clone())]);
        list.list.SetComputeRootSignature(&pipe.root);
        list.list.SetPipelineState(&pipe.pipeline);
        list.list
            .SetComputeRoot32BitConstants(0, 2, (&raw const params).cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, base_gpu);
        list.list
            .Dispatch(grid[0].div_ceil(COPY_GROUP), grid[1].div_ceil(COPY_GROUP), 1);
        list.list.ResourceBarrier(&to_srv);
        list7.Barrier(&global_group);
        crate::barriers::mark_dirty(list, crate::barriers::DIRTY_ALL);
    }
    list.keep(&distance.resource);
    list.keep(&owners.resource);
    list.hold(Box::new((Arc::clone(&pair), slot_token)));

    Some(pair)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Run alone in a fresh test process. Two tiny WARP committed textures,
    /// no host initialization, shaders, command lists or residency claim.
    #[test]
    #[ignore = "standalone WARP D3D12 COM lifetime, run exact test alone"]
    fn committed_snapshot_account_tracks_actual_resources_and_partial_pair_failure() {
        use crate::hostmem::{self, Pool};
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};

        assert!(crate::host::host_if_initialized().is_none());
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: the live WARP adapter is used only to create our device.
        unsafe {
            let factory = CreateDXGIFactory1::<IDXGIFactory4>().expect("DXGI factory");
            let warp: IDXGIAdapter = factory.EnumWarpAdapter().expect("WARP");
            D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_11_0, &mut device).expect("WARP device");
        }
        let device = device.expect("D3D12 device");
        let account = || hostmem::now().pools[Pool::RayReconstruction as usize];
        let base = account();
        let check = |bytes| assert_eq!(account(), [base[0] + bytes, base[1]]);
        let grid = [64, 64];
        let make = |format| create_snapshot_texture(&device, grid, format, "RR account test");
        let allocation = |resource: &ID3D12Resource| {
            // SAFETY: descriptor/allocation-info queries on the same live device.
            let (desc, info) = unsafe {
                let desc = resource.GetDesc();
                (desc, device.GetResourceAllocationInfo(0, &[desc]))
            };
            assert_eq!([desc.Width, u64::from(desc.Height)], grid.map(u64::from));
            assert!(info.SizeInBytes >= 64 * 64 * 4 && info.SizeInBytes != u64::MAX);
            info.SizeInBytes
        };
        for [first, second] in [
            [DXGI_FORMAT_R16G16_FLOAT, DXGI_FORMAT_R32_UINT],
            [crate::rr::water::SURFACE, crate::rr::water::DEPTH],
        ] {
            let a = make(first).expect("first snapshot");
            let a_bytes = allocation(&a);
            check(a_bytes);
            let b = make(second).expect("second snapshot");
            let b_bytes = allocation(&b);
            check(a_bytes + b_bytes);
            let pair = Arc::new(SnapshotPair { grid, textures: [a, b] });
            let route_or_list = pair.clone();
            let last_com = pair.textures[0].clone();
            drop(pair);
            check(a_bytes + b_bytes);
            drop(route_or_list);
            check(a_bytes);
            drop(last_com);
            check(0);

            // The hit tuple and water array both clean up a first success
            // when the second allocation fails. Inject only that failure.
            let partial_hit = (|| {
                let first = make(first)?;
                check(allocation(&first));
                let second: Option<ID3D12Resource> = None;
                let (Some(a), Some(b)) = (Some(first), second) else { return None };
                Some(SnapshotPair { grid, textures: [a, b] })
            })();
            assert!(partial_hit.is_none());
            check(0);
            let partial_water = (|| {
                let first = make(first)?;
                check(allocation(&first));
                let second: Option<ID3D12Resource> = None;
                Some(SnapshotPair { grid, textures: [first, second?] })
            })();
            assert!(partial_water.is_none());
            check(0);
        }
        assert!(crate::host::host_if_initialized().is_none());
    }

    fn sample_route(host: usize, grid: [u32; 2], render: [u32; 2], frame: u64) -> Route {
        Route {
            distance_host: host,
            owners_host: host + 1,
            depth_host: host + 2,
            grid,
            render,
            last_frame: frame,
            generation: GENERATION.load(Acquire),
            snapshot: None,
        }
    }

    #[test]
    fn copy_hlsl_compiles_under_fxc() {
        let code = crate::host::compile(
            COPY_HLSL,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
        )
        .expect("snapshot copy HLSL should compile");
        assert!(!code.is_empty());
    }

    #[test]
    fn stale_request_leaves_the_new_snapshot_pool_alone() {
        let current = [128, 64];
        let pool = Mutex::new(vec![SnapshotSlot::new(Arc::new(current))]);
        let generation = AtomicU64::new(8);
        let stale = |grid| {
            acquire_snapshot_with(
                &pool,
                &generation,
                grid,
                7,
                MAX_SNAPSHOT_SLOTS,
                |pair| *pair,
                || panic!("a stale request must not allocate"),
                || panic!("a stale request must not report pressure"),
            )
        };
        assert!(stale(current).is_none(), "reused a post-reset pair");
        assert!(stale([64, 32]).is_none());
        assert_eq!(pool.lock().unwrap().len(), 1, "evicted a post-reset pair");
    }

    #[test]
    fn acquire_snapshot_with_respects_held_cap_reuse_and_resize() {
        struct Fake {
            grid: [u32; 2],
            id: usize,
        }
        let pool: Mutex<Vec<SnapshotSlot<Fake>>> = Mutex::new(Vec::new());
        let epoch_gen = AtomicU64::new(7);
        let next = std::sync::atomic::AtomicUsize::new(0);
        let full_hits = std::sync::atomic::AtomicUsize::new(0);
        let alloc = |g: [u32; 2], epoch: u64| {
            acquire_snapshot_with(
                &pool,
                &epoch_gen,
                g,
                epoch,
                2,
                |x| x.grid,
                || {
                    // Texture creation must run outside the pool mutex.
                    assert!(pool.try_lock().is_ok(), "make must run unlocked");
                    let id = next.fetch_add(1, Relaxed);
                    Some(Fake { grid: g, id })
                },
                || {
                    full_hits.fetch_add(1, Relaxed);
                },
            )
        };

        // 1. Two held pairs for the same grid stay distinct (strong_count > 1 is never reused).
        let a = alloc([64, 32], 7).expect("slot 0");
        assert_eq!(a.id, 0);
        let b = alloc([64, 32], 7).expect("slot 1");
        assert_eq!(b.id, 1);
        assert_ne!(a.id, b.id);

        // 2. Full pool refuses another request while both are held.
        assert!(alloc([64, 32], 7).is_none());
        assert_eq!(full_hits.load(Relaxed), 1);

        // 3. Dropping the first pair permits same-grid reuse without new allocation.
        drop(a);
        let a2 = alloc([64, 32], 7).expect("reused slot 0");
        assert_eq!(a2.id, 0);
        assert_eq!(next.load(Relaxed), 2);

        // 4. Resizing retains held entries (`b`) while discarding idle mismatches (`a2` dropped).
        drop(a2);
        let c = alloc([128, 64], 7).expect("new size slot");
        assert_eq!(c.id, 2);
        {
            let guard = pool.lock().unwrap();
            assert_eq!(guard.len(), 2, "held [64,32] slot must stay alongside new [128,64] slot");
            assert!(guard.iter().any(|p| p.pair.id == b.id && p.pair.grid == [64, 32]));
            assert!(guard.iter().any(|p| p.pair.id == c.id && p.pair.grid == [128, 64]));
        }

        // 5. Stale epoch during unlocked `make` rejects insertion into pool.
        drop(b);
        let stale = acquire_snapshot_with(
            &pool,
            &epoch_gen,
            [128, 64],
            7,
            2,
            |x| x.grid,
            || {
                epoch_gen.fetch_add(1, Release);
                Some(Fake { grid: [128, 64], id: 99 })
            },
            || {},
        );
        assert!(stale.is_none());
        assert_eq!(pool.lock().unwrap().len(), 1);
    }

    #[test]
    fn snapshot_idle_trim_releases_surplus_while_other_pair_is_active() {
        let pool = Mutex::new(Vec::new());
        let epoch = AtomicU64::new(1);
        let grid = [1920, 1080];
        let size = snapshot_logical_bytes(grid);
        let acquire = || acquire_snapshot_with(
            &pool, &epoch, grid, 1, 8, |p: &[u32; 2]| *p,
            || Some(grid), || panic!("not full"),
        ).unwrap();
        let recording = acquire();
        // Another route can retain the same pair; neither reference is discarded.
        let route = recording.clone();
        let reused = acquire();
        let spare = acquire();
        let old_reused = Arc::downgrade(&reused);
        let old_spare = Arc::downgrade(&spare);
        drop(reused);
        drop(spare);
        let sweep = |now, debt| trim_snapshot_slots(&pool, now, debt, |p| *p);
        assert_eq!(sweep(0, size), 0);
        // Checkout between sweeps resets age even if it is returned at once.
        let reused = acquire();
        assert!(old_reused.ptr_eq(&Arc::downgrade(&reused)));
        drop(reused);
        assert_eq!(sweep(4999, size), 0);
        assert_eq!(sweep(5000, 0), 0);
        assert_eq!(sweep(5000, 1), size);
        assert!(old_spare.upgrade().is_none());
        assert!(old_reused.upgrade().is_some());
        assert!(Arc::ptr_eq(&recording, &route));
        assert_eq!(pool.lock().unwrap().len(), 2);
        // The reused pair starts aging at 4999. Holding an active route is
        // sufficient to keep its texture alive even after the list returns.
        drop(recording);
        assert_eq!(sweep(9998, size), 0);
        assert_eq!(sweep(9999, size), size);
        assert_eq!(pool.lock().unwrap().len(), 1);
        drop(route);
        assert_eq!(sweep(10000, size), 0);
        assert_eq!(sweep(15000, size), size);
        assert!(pool.lock().unwrap().is_empty());
    }

    #[test]
    fn snapshot_idle_trim_bounds_reclaim_to_sampled_logical_debt() {
        let pool = Mutex::new(Vec::new());
        let epoch = AtomicU64::new(1);
        let grid = [1920, 1080];
        let bytes = snapshot_logical_bytes(grid);
        assert_eq!(bytes, 16_588_800);
        assert_eq!(snapshot_logical_bytes([3840, 2160]), 66_355_200);
        let pairs: Vec<_> = (0..MAX_SNAPSHOT_SLOTS).map(|_| acquire_snapshot_with(
            &pool, &epoch, grid, 1, MAX_SNAPSHOT_SLOTS, |p: &[u32; 2]| *p,
            || Some(grid), || panic!("not full"),
        ).unwrap()).collect();
        drop(pairs);
        {
            let _guard = pool.lock().unwrap();
            assert_eq!(trim_snapshot_slots(&pool, 0, u64::MAX, |p| *p), 0);
        }
        assert_eq!(trim_snapshot_slots(&pool, 0, 0, |p| *p), 0);
        assert_eq!(trim_snapshot_slots(&pool, 5000, 2 * bytes + 1, |p| *p), 3 * bytes);
        assert_eq!(pool.lock().unwrap().len(), MAX_SNAPSHOT_SLOTS - 3);
        assert_eq!(trim_snapshot_slots(&pool, 5001, 0, |p| *p), 0);
        assert_eq!(trim_snapshot_slots(&pool, 5001, u64::MAX, |p| *p), 5 * bytes);
    }

    #[test]
    fn snapshot_idle_and_resize_release_outside_pool_mutex() {
        use std::sync::Weak;
        struct Probe {
            grid: [u32; 2],
            pool: Weak<Mutex<Vec<SnapshotSlot<Probe>>>>,
        }
        impl Drop for Probe {
            fn drop(&mut self) {
                if let Some(pool) = self.pool.upgrade() {
                    assert!(pool.try_lock().is_ok(), "snapshot destructor under pool mutex");
                }
            }
        }
        let pool = Arc::new(Mutex::new(Vec::new()));
        let epoch = AtomicU64::new(1);
        let acquire = |grid| acquire_snapshot_with(
            &pool, &epoch, grid, 1, 8, |p: &Probe| p.grid,
            || Some(Probe { grid, pool: Arc::downgrade(&pool) }), || panic!("not full"),
        ).unwrap();
        drop(acquire([64, 32]));
        drop(acquire([128, 64])); // resize extracts and drops old slot outside lock
        assert_eq!(pool.lock().unwrap().len(), 1);
        assert_eq!(trim_snapshot_slots(&pool, 0, u64::MAX, |p| p.grid), 0);
        assert_eq!(trim_snapshot_slots(&pool, SNAPSHOT_IDLE_MS, u64::MAX, |p| p.grid), 65536);
        assert!(pool.lock().unwrap().is_empty());
    }

    #[test]
    fn snapshot_idle_trim_requires_known_positive_small_local_debt() {
        use crate::cardmem::{Figures, SMALL_CARD};
        let sample = |budget, used| Some(Figures { budget, system: budget, used });
        let f = sample(4 << 30, 0).unwrap();
        assert_eq!(snapshot_trim_debt(None), 0);
        assert_eq!(snapshot_trim_debt(sample(0, 1)), 0);
        assert_eq!(snapshot_trim_debt(sample(SMALL_CARD, u64::MAX)), 0);
        assert_eq!(snapshot_trim_debt(sample(f.budget, f.target())), 0);
        assert_eq!(snapshot_trim_debt(sample(f.budget, f.target() + 1)), 1);
    }

    #[test]
    fn grid_matching_accepts_full_and_half_res_only() {
        assert_eq!(grid_matches_render([1968, 1104], [1968, 1104]), Some(false));
        assert_eq!(grid_matches_render([984, 552], [1968, 1104]), Some(true));
        assert_eq!(grid_matches_render([985, 553], [1969, 1105]), Some(true));
        assert_eq!(grid_matches_render([640, 360], [1968, 1104]), None);
        assert_eq!(grid_matches_render([0, 552], [1968, 1104]), None);
    }

    #[test]
    fn insert_prunes_stale_routes_lru_and_caps_capacity() {
        let mut table = RouteTable::new();
        insert_route(&mut table, sample_route(1, [984, 552], [1968, 1104], 10));
        insert_route(&mut table, sample_route(10, [984, 552], [1968, 1104], 11));
        insert_route(&mut table, sample_route(1, [984, 552], [1968, 1104], 10));
        assert_eq!(table.entries.len(), 2);
        assert_eq!(table.entries[0].distance_host, 10);
        assert_eq!(table.entries[1].distance_host, 1);

        insert_route(&mut table, sample_route(10, [984, 552], [1968, 1104], 30));
        assert_eq!(table.entries.len(), 1);
        assert_eq!(table.entries[0].distance_host, 10);

        for i in 0..(MAX_ROUTES + 4) {
            insert_route(
                &mut table,
                sample_route(100 + i * 10, [984, 552], [1968, 1104], 31),
            );
        }
        assert!(table.entries.is_empty());
        assert!(table.is_closed(31));
        assert!(select_route(&table, 31, [1968, 1104], None).is_none());
        insert_route(&mut table, sample_route(42, [984, 552], [1968, 1104], 32));
        assert!(select_route(&table, 32, [1968, 1104], None).is_some());
    }

    #[test]
    fn select_route_requires_exact_frame_and_fails_closed_on_ties() {
        let mut table = RouteTable::new();
        let a = sample_route(1, [984, 552], [1968, 1104], 10);
        let b = sample_route(50, [984, 552], [1968, 1104], 10);
        insert_route(&mut table, a.clone());
        // Exact frame matches; prior/future frames do not.
        assert_eq!(
            select_route(&table, 10, [1968, 1104], None).map(|r| r.distance_host),
            Some(a.distance_host)
        );
        assert!(select_route(&table, 11, [1968, 1104], None).is_none());
        assert!(select_route(&table, 9, [1968, 1104], None).is_none());

        // Same-frame ambiguity fails closed without depth key.
        insert_route(&mut table, b.clone());
        assert!(select_route(&table, 10, [1968, 1104], None).is_none());
        assert_eq!(
            select_route(&table, 10, [1968, 1104], Some(a.depth_host)).map(|r| r.distance_host),
            Some(a.distance_host)
        );
        assert_eq!(
            select_route(&table, 10, [1968, 1104], Some(b.depth_host)).map(|r| r.distance_host),
            Some(b.distance_host)
        );
    }

    #[test]
    fn ambiguity_survives_resource_reuse_by_another_frame() {
        let alone = crate::rr::Alone::new();
        alone.active();
        let size = [1968, 1104];
        let a = sample_route(1, [984, 552], size, 10);
        let b = sample_route(50, [984, 552], size, 10);
        submitted(&[a.clone(), b]);
        submitted(&[Route { last_frame: 11, ..a }]);
        let table = submitted_routes();
        assert!(select_route(&table, 10, size, None).is_none());
        assert_eq!(select_route(&table, 11, size, None).unwrap().distance_host, 1);
    }

    #[test]
    fn forget_generation_rejects_stale_submitted_routes() {
        let alone = crate::rr::Alone::new();
        alone.active();
        let render = [1968, 1104];
        let stale = sample_route(9, [984, 552], render, 42);
        submitted(std::slice::from_ref(&stale));
        assert!(has_route_for(render, 42));
        forget();
        assert!(!has_route_for(render, 42));
        assert!(snapshots().is_empty());
        submitted(&[stale]);
        assert!(submitted_routes().entries.is_empty());
        submitted(&[sample_route(9, [984, 552], render, 42)]);
        assert_eq!(submitted_routes().entries.len(), 1);
    }

    #[test]
    fn stale_route_pruning_uses_exclusive_age_bound() {
        let alone = crate::rr::Alone::new();
        alone.active();
        submitted(&[sample_route(1, [984, 552], [1968, 1104], 10)]);
        prune_stale_submitted(10 + MAX_AGE_FRAMES - 1);
        assert_eq!(submitted_routes().entries.len(), 1);
        prune_stale_submitted(10 + MAX_AGE_FRAMES);
        assert!(submitted_routes().entries.is_empty());
    }

    #[test]
    fn delayed_old_frame_and_stale_prune_do_not_drop_newer_ambiguity() {
        let alone = crate::rr::Alone::new();
        alone.active();
        let size = [1968, 1104];
        let a11 = sample_route(1, [984, 552], size, 11);
        let b11 = sample_route(11, [984, 552], size, 11);
        let c3 = sample_route(21, [984, 552], size, 3);
        let d11 = sample_route(31, [984, 552], size, 11);
        submitted(&[a11, b11, c3, d11]);
        assert!(select_route(&submitted_routes(), 11, size, None).is_none());
        prune_stale_submitted(3);
        assert!(select_route(&submitted_routes(), 11, size, None).is_none());
        assert_eq!(submitted_routes().entries.len(), 3);
    }

    #[test]
    fn evicted_oldest_frame_stays_closed_against_delayed_arrival() {
        let alone = crate::rr::Alone::new();
        alone.active();
        let size = [1968, 1104];
        for k in 0..6usize {
            submitted(&[sample_route(k * 10 + 1, [984, 552], size, 10)]);
        }
        for k in 0..6usize {
            submitted(&[sample_route(k * 10 + 1, [984, 552], size, 11)]);
        }
        for k in 0..5usize {
            submitted(&[sample_route(k * 10 + 1, [984, 552], size, 12)]);
        }
        // Frame 10 was evicted whole on the 17th entry; delayed G10 must stay closed.
        submitted(&[sample_route(999, [984, 552], size, 10)]);
        assert!(select_route(&submitted_routes(), 10, size, None).is_none());
        assert!(submitted_routes().is_closed(10));
        // Even clearing newer entries does not reopen closed frame 10 until forget().
        submitted_routes().entries.clear();
        assert!(select_route(&submitted_routes(), 10, size, None).is_none());
        forget();
        assert!(!submitted_routes().is_closed(10));
    }

    fn sample_snapshot_pair(grid: [u32; 2]) -> Arc<SnapshotPair> {
        use crate::resource::copyback_tests::resource_interface;

        Arc::new(SnapshotPair {
            grid,
            textures: [resource_interface(), resource_interface()],
        })
    }

    fn sample_route_with_snapshot(
        tag: usize,
        grid: [u32; 2],
        render: [u32; 2],
        frame: u64,
        pair: Arc<SnapshotPair>,
    ) -> Route {
        let mut r = sample_route(tag, grid, render, frame);
        r.snapshot = Some(pair);
        r
    }

    #[test]
    fn inline_take_rejects_pre_forget_generation() {
        let _alone = crate::rr::Alone::new();
        forget();
        let grid = [984, 552];
        let render = [1968, 1104];
        let stale_pair = sample_snapshot_pair(grid);
        let stale = sample_route_with_snapshot(7, grid, render, 5, stale_pair.clone());

        // Before forget(): the route is accepted with its exact snapshot.
        let before = take_from_slice(&[stale.clone()], 5, render, None)
            .expect("route must be accepted before forget()");
        assert!(Arc::ptr_eq(&before.pair, &stale_pair));

        forget();
        // After forget(): the stale route is rejected even though it carries a snapshot.
        assert!(take_from_slice(&[stale.clone()], 5, render, None).is_none());

        // A fresh route for the same frame/render wins over the stale route in either order.
        let fresh_pair = sample_snapshot_pair(grid);
        let fresh = sample_route_with_snapshot(8, grid, render, 5, fresh_pair.clone());
        let picked_first = take_from_slice(&[fresh.clone(), stale.clone()], 5, render, None)
            .expect("fresh route must be accepted alongside stale route");
        assert!(Arc::ptr_eq(&picked_first.pair, &fresh_pair));
        let picked_second = take_from_slice(&[stale, fresh.clone()], 5, render, None)
            .expect("fresh route must be accepted after stale route");
        assert!(Arc::ptr_eq(&picked_second.pair, &fresh_pair));

        // Ambiguity control: two distinct fresh routes for the same frame fail closed.
        let fresh2 = sample_route_with_snapshot(9, grid, render, 5, sample_snapshot_pair(grid));
        assert!(take_from_slice(&[fresh, fresh2], 5, render, None).is_none());
    }

    #[test]
    fn same_key_snapshot_refresh_keeps_newer_frame_in_both_orders() {
        let alone = crate::rr::Alone::new();
        alone.active();
        let grid = [984, 552];
        let render = [1968, 1104];

        // Forward order: A10 then A11 -> A10's snapshot is cleared, A11's survives.
        let snap10 = sample_snapshot_pair(grid);
        let snap11 = sample_snapshot_pair(grid);
        submitted(&[sample_route_with_snapshot(1, grid, render, 10, snap10)]);
        submitted(&[sample_route_with_snapshot(1, grid, render, 11, snap11.clone())]);
        assert!(take_submitted(10, render, None).is_none());
        let got11 = take_submitted(11, render, None).expect("newer frame 11 must keep snapshot");
        assert!(Arc::ptr_eq(&got11.pair, &snap11));

        // Reverse order: A11 then delayed A10 -> A11's snapshot survives, A10's is dropped.
        forget();
        let snap11_rev = sample_snapshot_pair(grid);
        let snap10_rev = sample_snapshot_pair(grid);
        submitted(&[sample_route_with_snapshot(1, grid, render, 11, snap11_rev.clone())]);
        submitted(&[sample_route_with_snapshot(1, grid, render, 10, snap10_rev)]);
        assert!(take_submitted(10, render, None).is_none());
        let got11_rev = take_submitted(11, render, None)
            .expect("delayed older frame must not clear newer frame snapshot");
        assert!(Arc::ptr_eq(&got11_rev.pair, &snap11_rev));

        // Same-frame replacement: a second A11 refreshes the snapshot.
        let snap11_b = sample_snapshot_pair(grid);
        submitted(&[sample_route_with_snapshot(1, grid, render, 11, snap11_b.clone())]);
        let got11_b = take_submitted(11, render, None).expect("second A11 must replace snapshot");
        assert!(Arc::ptr_eq(&got11_b.pair, &snap11_b));
        forget();
    }

    #[test]
    fn full_table_delayed_older_frame_closes_itself_without_evicting_newer() {
        let alone = crate::rr::Alone::new();
        alone.active();
        let grid = [984, 552];
        let render = [1968, 1104];

        let snap10 = sample_snapshot_pair(grid);
        submitted(&[sample_route_with_snapshot(1, grid, render, 10, snap10.clone())]);
        for frame in 11..=15u64 {
            for tag in 2..=4usize {
                submitted(&[sample_route_with_snapshot(
                    tag,
                    grid,
                    render,
                    frame,
                    sample_snapshot_pair(grid),
                )]);
            }
        }
        assert_eq!(submitted_routes().entries.len(), MAX_ROUTES);

        // Delayed frame 9 is within MAX_AGE_FRAMES of 15, but older than every resident frame.
        // It must close itself rather than evicting valid frame 10.
        submitted(&[sample_route_with_snapshot(9, grid, render, 9, sample_snapshot_pair(grid))]);
        assert!(submitted_routes().is_closed(9));
        assert!(!submitted_routes().is_closed(10));
        let got10 = take_submitted(10, render, None)
            .expect("frame 10 must survive a delayed older frame 9 arrival");
        assert!(Arc::ptr_eq(&got10.pair, &snap10));
        forget();
    }

    #[test]
    fn has_route_for_reserves_prelude_before_submission_without_exposing_unsubmitted_snapshot() {
        let _alone = crate::rr::Alone::new();
        forget();
        let render = [1968, 1104];
        *LAST_NOTED.lock().unwrap_or_else(|e| e.into_inner()) = Some((render, 100));
        assert!(has_route_for(render, 100));
        assert!(has_route_for(render, 100 + MAX_AGE_FRAMES - 1));
        assert!(!has_route_for(render, 100 + MAX_AGE_FRAMES));
        assert!(take_submitted(100, render, None).is_none());
        forget();
    }
}
