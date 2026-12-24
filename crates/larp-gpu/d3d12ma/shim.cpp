// The layer's use of D3D12 Memory Allocator (D3D12MemAlloc.h, D3D12MemAlloc.cpp: AMD's, v3.3.0, as
// released but for one change, marked `larp:`, in `BlockMetadata_TLSF::CreateAllocationRequest`;
// LICENSE.txt, NOTICES.txt), as C functions for `larp_gpu::texheap`.
//
// A texture is placed in a piece of a heap of one of three pools of the allocator's: by what the heap
// may hold (textures that are targets, and those that are not: as the lowest heap tier wants them),
// and the textures placed on 4 KiB apart from the others (below).
// The pools have a fixed heap size. That is what keeps the allocator's own budget rule out: in its
// default pools, and in a pool that sizes its heaps itself, an allocation made while the process is
// over the system's budget gets a heap of its own before the heaps there are looked at
// (`CalcAllocationParams`, `AllocateMemory`), so their free space is never taken again and every
// texture is a heap. A pool with a fixed heap size has no such path. Whether a pool may make a heap
// is the caller's word (`grow`).
//
// Small-resource eligibility follows D3D12MA's mip-zero tile rule (`larp_mip0_fits_small`, in
// `src/texheap.rs`): an array is judged per slice, while a volume includes its full depth. The device must also grant 4 KiB alignment and report a
// smaller allocation. Only pieces up to 128 KiB use their own pool; mixing larger arrays with the
// small streamed textures would fragment the pool and strand space needed by larger allocations.
//
// The piece is the texture's private data, so it goes back to the allocator when the host destroys
// the texture, whoever held it last.
#include "D3D12MemAlloc.h"

// {5C2E8E1B-93F4-4B0C-A6D1-3E7F0B2A9C44}
static const GUID PIECE = { 0x5c2e8e1b, 0x93f4, 0x4b0c, { 0xa6, 0xd1, 0x3e, 0x7f, 0x0b, 0x2a, 0x9c, 0x44 } };

struct Heaps {
    D3D12MA::Allocator* allocator;
    // [0] textures that are no targets, [1] targets, [2] textures placed on 4 KiB (no targets).
    D3D12MA::Pool* pools[3];
    UINT64 block;
    // Pieces are placed in the smallest free space that takes them (`larp_d3d12ma_set_fit`).
    bool fit;
};

static D3D12_HEAP_FLAGS holds(int target) {
    return target ? D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES : D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES;
}

// The allocator and its pools of heaps of `block` bytes.
extern "C" HRESULT larp_d3d12ma_create(ID3D12Device* device, IDXGIAdapter* adapter, UINT64 block, Heaps** heaps) {
    *heaps = nullptr;
    D3D12MA::ALLOCATOR_DESC desc = {};
    desc.pDevice = device;
    desc.pAdapter = adapter;
    // A heap is not zeroed at its making: a piece holds what the texture before it held anyway.
    desc.Flags = D3D12MA::ALLOCATOR_FLAG_DEFAULT_POOLS_NOT_ZEROED;
    Heaps made = {};
    made.block = block;
    HRESULT hr = D3D12MA::CreateAllocator(&desc, &made.allocator);
    for (int i = 0; SUCCEEDED(hr) && i < 3; ++i) {
        D3D12MA::POOL_DESC pool = {};
        pool.HeapProperties.Type = D3D12_HEAP_TYPE_DEFAULT;
        pool.HeapFlags = holds(i == 1) | D3D12MA_RECOMMENDED_HEAP_FLAGS;
        pool.BlockSize = block;
        hr = made.allocator->CreatePool(&pool, &made.pools[i]);
        if (SUCCEEDED(hr)) made.pools[i]->LarpSetPoolIndex(static_cast<UINT32>(i));
    }
    if (FAILED(hr)) {
        for (D3D12MA::Pool* pool : made.pools)
            if (pool) pool->Release();
        if (made.allocator) made.allocator->Release();
        return hr;
    }
    *heaps = new Heaps(made);
    return S_OK;
}

// Shared with the Rust placed-resource path. Counts rounded mip0 tiles
// before the driver sees a request for small placement.
extern "C" int larp_mip0_fits_small(const D3D12_RESOURCE_DESC* desc);

// Alignment eligibility is per mip-zero slice, but fragmentation depends on the
// entire allocation. Keep only genuinely small pieces in the dedicated 4 KiB pool.
constexpr int pool_for(bool on_small, UINT64 bytes, int target) {
    return on_small && bytes <= (128ULL << 10) ? 2 : target;
}
static_assert(pool_for(true, 128 << 10, 0) == 2);
static_assert(pool_for(true, 132 << 10, 0) == 0);
static_assert(pool_for(false, 4096, 1) == 1);

// DirectX-Headers exposes the COM return buffer explicitly on Windows GNU.
static D3D12_RESOURCE_ALLOCATION_INFO allocation_info(ID3D12Device* device, const D3D12_RESOURCE_DESC* desc) {
#if defined(_MSC_VER) || !defined(_WIN32)
    return device->GetResourceAllocationInfo(0, 1, desc);
#else
    D3D12_RESOURCE_ALLOCATION_INFO info;
    return *device->GetResourceAllocationInfo(&info, 0, 1, desc);
#endif
}

// What `desc` takes placed on 4 KiB, where that is allowed and is less than `whole` (what it takes
// at the default alignment): `desc` then names that alignment, as the placed texture's description
// must. Not for a target (the host allows those only the default) nor a texture of several samples.
// A host that cannot place on 4 KiB answers with the default alignment, with a size made larger so
// that it can align the texture itself (vkd3d-proton, where the driver wants more), or with no
// size: each leaves `desc` as it was.
static bool on_4k(ID3D12Device* device, D3D12_RESOURCE_DESC* desc, D3D12_RESOURCE_ALLOCATION_INFO* whole) {
    if (!larp_mip0_fits_small(desc))
        return false;
    desc->Alignment = D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT;
    const D3D12_RESOURCE_ALLOCATION_INFO on = allocation_info(device, desc);
    if (on.SizeInBytes != UINT64_MAX && on.Alignment == D3D12_SMALL_RESOURCE_PLACEMENT_ALIGNMENT &&
        on.SizeInBytes < whole->SizeInBytes) {
        *whole = on;
        return true;
    }
    desc->Alignment = 0;
    return false;
}

// A piece of `info`'s size and alignment of a heap of the pool of targets (`target`), of the textures
// on 4 KiB (`on_small`) or of the other textures; `how` as `larp_d3d12ma_texture`'s, without the 4.
static HRESULT allocate(Heaps* heaps, const D3D12_RESOURCE_ALLOCATION_INFO* info, bool on_small, int target, BOOL grow,
                        D3D12MA::Allocation** out, UINT32* how) {
    *out = nullptr;
    *how = 0;
    D3D12MA::Allocation* piece = nullptr;
    HRESULT hr;
    if (info->SizeInBytes > heaps->block) {
        D3D12MA::ALLOCATION_DESC own = {};
        own.HeapType = D3D12_HEAP_TYPE_DEFAULT;
        own.ExtraHeapFlags = holds(target);
        own.Flags = D3D12MA::ALLOCATION_FLAG_COMMITTED;
        hr = heaps->allocator->AllocateMemory(&own, info, &piece);
        *how = 2;
    } else {
        D3D12MA::ALLOCATION_DESC in = {};
        in.CustomPool = heaps->pools[pool_for(on_small, info->SizeInBytes, target)];
        const D3D12MA::ALLOCATION_FLAGS fit =
            heaps->fit ? D3D12MA::ALLOCATION_FLAG_STRATEGY_MIN_MEMORY : D3D12MA::ALLOCATION_FLAG_NONE;
        in.Flags = grow ? fit : fit | D3D12MA::ALLOCATION_FLAG_NEVER_ALLOCATE;
        hr = heaps->allocator->AllocateMemory(&in, info, &piece);
        if (FAILED(hr) && !grow) {
            in.Flags = fit;
            hr = heaps->allocator->AllocateMemory(&in, info, &piece);
            *how = 1;
        }
    }
    if (SUCCEEDED(hr)) *out = piece;
    return hr;
}

// A texture of `desc` in `state`, placed in a piece of `info`'s size and alignment (what the device
// answered for `desc`) of a heap, of the pool of the textures on 4 KiB with `on_small`; `how` as
// `larp_d3d12ma_texture`'s, without the 4.
struct WarmedOut {
    ID3D12Heap* heaps[2];
    UINT32 pools[2];
    UINT64 gens[2];
    UINT32 count;
};

static HRESULT place(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* desc,
                     const D3D12_RESOURCE_ALLOCATION_INFO* info, bool on_small, D3D12_RESOURCE_STATES state, BOOL grow,
                     ID3D12Resource** texture, UINT32* how, WarmedOut* warmed) {
    *texture = nullptr;
    const int target = (desc->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)) != 0;
    D3D12MA::Allocation* piece = nullptr;
    HRESULT hr = allocate(heaps, info, on_small, target, grow, &piece, how);
    if (FAILED(hr)) return hr;
    // Capture any woken cold heap BEFORE CreatePlacedResource / SetPrivateDataInterface
    // so even a failed placement (including 4 KiB -> default alignment fallback) still
    // restores WDDM NORMAL priority on the woken heap.
    if (warmed && warmed->count < 2) {
        ID3D12Heap* wh = nullptr;
        UINT32 wp = 0;
        UINT64 wg = 0;
        if (piece->LarpTakeWarmed(&wh, &wp, &wg) && wh) {
            warmed->heaps[warmed->count] = wh;
            warmed->pools[warmed->count] = wp;
            warmed->gens[warmed->count] = wg;
            ++warmed->count;
        }
    }
    hr = device->CreatePlacedResource(piece->GetHeap(), piece->GetOffset(), desc, state, nullptr, IID_PPV_ARGS(texture));
    if (SUCCEEDED(hr)) hr = (*texture)->SetPrivateDataInterface(PIECE, piece);
    // The texture holds the piece now; where it does not, this gives the piece back.
    piece->Release();
    if (FAILED(hr) && *texture) {
        (*texture)->Release();
        *texture = nullptr;
    }
    return hr;
}

// A texture of `asked` in `state`, placed in a piece of a heap; `bytes` is the piece's size. With
// `grow` its pool may make a heap for it; without, it is placed in the heaps there are, and only
// where none has room is a heap made all the same (`how` 1: the texture is needed). A texture
// larger than a heap gets a heap of its own (`how` 2). `how` has 4 added for a texture placed on
// 4 KiB, and `saved` is what that took less than the default alignment would have. A texture the
// device said it places on 4 KiB and then does not is placed at the default alignment.
extern "C" HRESULT larp_d3d12ma_texture(Heaps* heaps, ID3D12Device* device, const D3D12_RESOURCE_DESC* asked,
                                           D3D12_RESOURCE_STATES state, BOOL grow, ID3D12Resource** texture,
                                           UINT64* bytes, UINT32* how, UINT64* saved,
                                           ID3D12Heap** warmed_heaps, UINT32* warmed_pools, UINT64* warmed_gens,
                                           UINT32* warmed_count) {
    *texture = nullptr;
    *how = 0;
    *saved = 0;
    if (warmed_count) *warmed_count = 0;
    WarmedOut warmed = {};
    auto flush_warmed = [&]() {
        if (warmed_count && warmed_heaps && warmed_pools && warmed_gens) {
            *warmed_count = warmed.count;
            for (UINT32 i = 0; i < warmed.count; ++i) {
                warmed_heaps[i] = warmed.heaps[i];
                warmed_pools[i] = warmed.pools[i];
                warmed_gens[i] = warmed.gens[i];
            }
        } else {
            for (UINT32 i = 0; i < warmed.count; ++i) {
                if (warmed.heaps[i]) warmed.heaps[i]->Release();
            }
        }
    };
    D3D12_RESOURCE_DESC desc = *asked;
    const D3D12_RESOURCE_ALLOCATION_INFO whole = allocation_info(device, &desc);
    if (whole.SizeInBytes == UINT64_MAX) return E_INVALIDARG;
    D3D12_RESOURCE_ALLOCATION_INFO info = whole;
    // Dedicated heaps have no neighbours to use the tail. Do not probe or
    // count small-alignment savings when the default footprint exceeds a block.
    if (whole.SizeInBytes <= heaps->block && on_4k(device, &desc, &info)) {
        *bytes = info.SizeInBytes;
        if (SUCCEEDED(place(heaps, device, &desc, &info, true, state, grow, texture, how, &warmed))) {
            *how += 4;
            *saved = whole.SizeInBytes - info.SizeInBytes;
            flush_warmed();
            return S_OK;
        }
        desc.Alignment = 0;
    }
    *bytes = whole.SizeInBytes;
    const HRESULT hr = place(heaps, device, &desc, &whole, false, state, grow, texture, how, &warmed);
    flush_warmed();
    return hr;
}

// The bytes of the allocator's heaps of the card's own memory, and those of them in pieces taken (the
// allocator's own counts; no pass over its heaps).
// Whether `heaps`' pools keep the heaps that empty, for the layer to give back by its ceiling
// (`larp_d3d12ma_keep_empty`); off, the allocator's default, they give them back as upstream does.
extern "C" void larp_d3d12ma_set_keep_empty(Heaps* heaps, int keep) {
    heaps->allocator->LarpSetKeepEmptyBlocks(keep != 0);
}

// Whether a piece goes into the smallest free space that takes it, which leaves larger spaces whole.
// Off, the allocator looks among larger spaces first, which is a shorter search. Set before the
// first piece.
extern "C" void larp_d3d12ma_set_fit(Heaps* heaps, int fit) {
    heaps->fit = fit != 0;
}

extern "C" void larp_d3d12ma_bytes(Heaps* heaps, UINT64* all, UINT64* taken) {
    D3D12MA::Budget own = {};
    heaps->allocator->GetBudget(&own, nullptr);
    *all = own.Stats.BlockBytes;
    *taken = own.Stats.AllocationBytes;
}

// The pools' heaps: their count and bytes (a pass over them, for a line said now and then), and how
// many of them are empty and kept. What `larp_d3d12ma_bytes` counts beyond these bytes is in heaps
// of one texture.
extern "C" void larp_d3d12ma_blocks(Heaps* heaps, UINT64* count, UINT64* bytes, UINT64* spare) {
    *count = 0;
    *bytes = 0;
    *spare = 0;
    for (D3D12MA::Pool* pool : heaps->pools) {
        D3D12MA::Statistics s = {};
        pool->GetStatistics(&s);
        *count += s.BlockCount;
        *bytes += s.BlockBytes;
        *spare += pool->GetEmptyBlockCount();
    }
}

// The bytes of the pools' empty heaps together: how many there are, which the pools keep as heaps
// empty and fill (no pass over the heaps), by the heaps' one size.
extern "C" UINT64 larp_d3d12ma_empty_bytes(Heaps* heaps) {
    UINT64 empty = 0;
    for (D3D12MA::Pool* pool : heaps->pools) empty += pool->GetEmptyBlockCount();
    return empty * heaps->block;
}

// The pool holding the heap that has been empty the longest, and when it emptied (`GetTickCount64`,
// ms); null with no empty heap. A pass over the heaps.
static D3D12MA::Pool* oldest_empty(Heaps* heaps, UINT64* since) {
    D3D12MA::Pool* oldest = nullptr;
    *since = UINT64_MAX;
    for (D3D12MA::Pool* pool : heaps->pools) {
        UINT64 at = 0;
        if (pool->GetOldestEmptySince(&at) && at < *since) {
            oldest = pool;
            *since = at;
        }
    }
    return oldest;
}

// How long, in ms, the heap that has been empty the longest has been empty, whichever pool holds
// it; 0 with none. A pass over the heaps: for a line, not a frame.
extern "C" UINT64 larp_d3d12ma_oldest_empty_ms(Heaps* heaps) {
    UINT64 since = 0;
    return oldest_empty(heaps, &since) ? GetTickCount64() - since : 0;
}

// Gives empty heaps back to the driver until the pools together hold `max_bytes` of them or fewer,
// the heap that has been empty the longest first, whichever pool holds it (the ceiling is
// `crate::cardmem`'s word, by the card's room). `min_age_ms` leaves blocks emptied more recently
// than that duration untouched (`0` means no minimum age). Pools keep all empty blocks only when
// `larp_d3d12ma_set_keep_empty` is enabled (Intel); upstream mode outside Intel keeps at most one
// spare per pool. Cheap while the pools hold no more than `max_bytes`.
extern "C" void larp_d3d12ma_keep_empty(Heaps* heaps, UINT64 max_bytes, UINT64 min_age_ms) {
    UINT64 empty = larp_d3d12ma_empty_bytes(heaps);
    while (empty > max_bytes) {
        UINT64 since = 0;
        D3D12MA::Pool* oldest = oldest_empty(heaps, &since);
        if (oldest == nullptr) break;
        if (min_age_ms != 0 && GetTickCount64() - since < min_age_ms) break;
        if (!oldest->ReleaseOldestEmptyBlock(min_age_ms)) break;
        empty -= heaps->block;
    }
}

// A piece of `size` bytes on `alignment` for a texture the caller places itself (the title's texture
// objects, `larp_gpu::texheap::title_piece`): of the pool of targets (`target`), of the textures on
// 4 KiB (`on_small`) or of the other textures; `how` as `larp_d3d12ma_texture`'s, without the 4. The
// heap is the piece's (no reference of the caller's). The caller gives the piece to the texture
// (`larp_d3d12ma_attach`) or lets it go (`larp_d3d12ma_let_go`).
extern "C" HRESULT larp_d3d12ma_piece(Heaps* heaps, UINT64 size, UINT64 alignment, int target, int on_small,
                                         BOOL grow, D3D12MA::Allocation** piece, ID3D12Heap** heap, UINT64* offset,
                                         UINT32* how) {
    *heap = nullptr;
    *offset = 0;
    D3D12_RESOURCE_ALLOCATION_INFO info = {};
    info.SizeInBytes = size;
    info.Alignment = alignment;
    HRESULT hr = allocate(heaps, &info, on_small != 0, target, grow, piece, how);
    if (SUCCEEDED(hr)) {
        *heap = (*piece)->GetHeap();
        *offset = (*piece)->GetOffset();
    }
    return hr;
}

// `piece` becomes `texture`'s private data, given back when the host destroys the texture; the
// caller's reference on the piece goes either way.
extern "C" HRESULT larp_d3d12ma_attach(D3D12MA::Allocation* piece, ID3D12Resource* texture) {
    const HRESULT hr = texture->SetPrivateDataInterface(PIECE, piece);
    piece->Release();
    return hr;
}

// GetPrivateData gives the caller one reference. Query before publishing the
// resource, so maintenance never queries a driver under the handles' lock.
extern "C" D3D12MA::Allocation* larp_d3d12ma_location(ID3D12Resource* texture, UINT64* heap, UINT64* bytes,
                                                      UINT32* pool, UINT64* gen) noexcept {
    D3D12MA::Allocation* piece = nullptr;
    UINT size = sizeof(piece);
    if (FAILED(texture->GetPrivateData(PIECE, &size, &piece)) || !piece) return nullptr;
    *heap = reinterpret_cast<UINT64>(piece->GetHeap());
    *bytes = piece->GetSize();
    piece->LarpBlockInfo(pool, gen);
    return piece;
}

extern "C" BOOL larp_d3d12ma_take_warmed_piece(D3D12MA::Allocation* piece, ID3D12Heap** heap, UINT32* pool,
                                               UINT64* gen) noexcept {
    *heap = nullptr;
    *pool = 0;
    *gen = 0;
    return piece ? piece->LarpTakeWarmed(heap, pool, gen) : FALSE;
}

extern "C" BOOL larp_d3d12ma_residency_blocks(Heaps* heaps, UINT32 pool, UINT64* rows, UINT64 capacity,
                                              UINT64* count) noexcept {
    return (pool == 0 || pool == 2) && heaps->pools[pool]->LarpResidencyBlocks(rows, capacity, count);
}

extern "C" BOOL larp_d3d12ma_mark_cold(Heaps* heaps, UINT32 pool, UINT64 heap, UINT64 gen, UINT64 expected_taken,
                                       ID3D12Heap** out_heap) noexcept {
    *out_heap = nullptr;
    return (pool == 0 || pool == 2) && heaps->pools[pool]->LarpMarkCold(heap, gen, expected_taken, out_heap);
}

extern "C" BOOL larp_d3d12ma_mark_warm(Heaps* heaps, UINT32 pool, UINT64 heap, UINT64 gen,
                                       ID3D12Heap** out_heap) noexcept {
    *out_heap = nullptr;
    return (pool == 0 || pool == 2) && heaps->pools[pool]->LarpMarkWarm(heap, gen, out_heap);
}

extern "C" void larp_d3d12ma_warm_all(Heaps* heaps, UINT32 pool, ID3D12Heap** out_heaps, UINT64* out_gens,
                                      UINT64 capacity, UINT64* count) noexcept {
    *count = 0;
    if (pool == 0 || pool == 2) {
        heaps->pools[pool]->LarpWarmAll(out_heaps, out_gens, capacity, count);
    }
}

extern "C" INT32 larp_d3d12ma_is_cold(Heaps* heaps, UINT32 pool, UINT64 gen) noexcept {
    if (pool != 0 && pool != 2) return -1;
    return heaps->pools[pool]->LarpIsCold(gen);
}

extern "C" BOOL larp_d3d12ma_leaving(D3D12MA::Allocation* piece) noexcept {
    return piece && piece->LarpLeaving();
}

// State per pool: revision, bytes pending return, heaps draining, heap count,
// occupied bytes. Each pool reports pending and occupied under the same lock.
extern "C" void larp_d3d12ma_state(Heaps* heaps, UINT64* state) noexcept {
    for (int i = 0; i < 3; ++i) {
        UINT64* s = state + 5 * i;
        heaps->pools[i]->LarpState(s, s + 1, s + 2, s + 3, s + 4);
    }
}

// Each row belongs to the requested pool. The caller caches it with the
// revision and occupancy threshold and retries a raced scan on the next look.
extern "C" BOOL larp_d3d12ma_sparse(Heaps* heaps, UINT32 pool, UINT64 revision, UINT64 most,
                                   UINT64* pairs, UINT64 capacity, UINT64* count) noexcept {
    return (pool == 0 || pool == 2) && most <= 1000 &&
        heaps->pools[pool]->LarpSparse(revision, most, pairs, capacity, count);
}

extern "C" BOOL larp_d3d12ma_sparse_live(Heaps* heaps, UINT32 pool, UINT64 revision, UINT64 most,
                                        UINT64* triples, UINT64 capacity, UINT64* count) noexcept {
    return (pool == 0 || pool == 2) && most <= 1000 &&
        heaps->pools[pool]->LarpSparseLive(revision, most, triples, capacity, count);
}

// Relocates a non-target texture into existing free space of a non-draining, non-empty,
// non-wholly-retiring block in the same pool (`ALLOCATION_FLAG_NEVER_ALLOCATE`).
// Never creates a new heap.
extern "C" HRESULT larp_d3d12ma_relocate_texture(Heaps* heaps, ID3D12Device* device,
                                                const D3D12_RESOURCE_DESC* asked,
                                                D3D12_RESOURCE_STATES state,
                                                ID3D12Resource** texture, UINT64* bytes) {
    *texture = nullptr;
    *bytes = 0;
    const int target = (asked->Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)) != 0;
    if (target) return E_INVALIDARG;
    D3D12_RESOURCE_DESC desc = *asked;
    desc.Alignment = 0;
    const D3D12_RESOURCE_ALLOCATION_INFO whole = allocation_info(device, &desc);
    if (whole.SizeInBytes == UINT64_MAX || whole.SizeInBytes > heaps->block) return E_OUTOFMEMORY;
    D3D12_RESOURCE_ALLOCATION_INFO info = whole;
    bool on_small = false;
    if (on_4k(device, &desc, &info)) {
        on_small = true;
    } else {
        desc.Alignment = 0;
        info = whole;
    }
    auto try_place = [&](D3D12MA::Pool* pool, const D3D12_RESOURCE_DESC& d,
                         const D3D12_RESOURCE_ALLOCATION_INFO& ai) -> HRESULT {
        D3D12MA::Allocation* piece = nullptr;
        HRESULT hr = pool->LarpAllocateNonDraining(ai.SizeInBytes, ai.Alignment, &piece);
        if (FAILED(hr)) return hr;
        hr = device->CreatePlacedResource(piece->GetHeap(), piece->GetOffset(), &d, state, nullptr, IID_PPV_ARGS(texture));
        if (SUCCEEDED(hr)) hr = (*texture)->SetPrivateDataInterface(PIECE, piece);
        piece->Release();
        if (FAILED(hr)) {
            if (*texture) {
                (*texture)->Release();
                *texture = nullptr;
            }
            return hr;
        }
        *bytes = ai.SizeInBytes;
        return S_OK;
    };
    D3D12MA::Pool* pool = heaps->pools[pool_for(on_small, info.SizeInBytes, 0)];
    HRESULT hr = try_place(pool, desc, info);
    if (FAILED(hr) && on_small) {
        desc.Alignment = 0;
        info = whole;
        hr = try_place(heaps->pools[0], desc, info);
    }
    return hr;
}

extern "C" BOOL larp_d3d12ma_drain(Heaps* heaps, UINT32 pool, UINT64 heap, UINT64 taken) noexcept {
    return (pool == 0 || pool == 2) && heaps->pools[pool]->LarpDrain(heap, taken);
}

extern "C" BOOL larp_d3d12ma_undrain(Heaps* heaps, UINT32 pool, UINT64 heap) noexcept {
    return (pool == 0 || pool == 2) && heaps->pools[pool]->LarpUndrain(heap);
}

extern "C" BOOL larp_d3d12ma_is_draining(Heaps* heaps, UINT32 pool, UINT64 heap) noexcept {
    return (pool == 0 || pool == 2) && heaps->pools[pool]->LarpIsDraining(heap);
}

// A piece no texture took.
extern "C" void larp_d3d12ma_let_go(D3D12MA::Allocation* piece) {
    piece->Release();
}
