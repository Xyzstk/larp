//! The title's barrier groups and the layer's own waits on host lists.
//!
//! The title records its orderings as barrier groups only (`BarrierX`,
//! `crate::list` `barrier_groups`): PC `D3D12_BARRIER_GROUP`s of buffer and
//! texture barriers, the values PC sync, access and layout constants.
//! Buffers with one exclusive host copy can use a whole-buffer barrier. Other
//! buffer entries become globals, except for NONE syncs and
//! read pairs already covered by an adjacent full barrier. Texture
//! entries become barriers on host textures ([`Read::texture`]).
//! Empty batches record nothing. In general there is no unique counterpart:
//! a title buffer's bytes are served by
//! whichever host buffer holds their address (its host copy,
//! `crate::shadow`; the graphics heap's one buffer, `crate::heapfeed`; a
//! piece's buffer, `crate::pieces`), so no one host
//! resource stands for it. Clamp scratch and independent copies can name
//! their resources. Other waits use globals ([`Wait`]).
//!
//! # Textures
//!
//! A title texture's host texture is in the layout the title's records
//! state, subresource by subresource, at every point of the order in which
//! the lists are submitted. The title makes that true by itself: it creates
//! the texture with its initial layout (the host texture is made in it,
//! `crate::resource` `hosted`, at its first use or at the first barrier
//! that names it, so that none is recorded without it), records a barrier
//! wherever a use needs another layout, and states a list's first use of a
//! texture in a list of its own that it submits ahead.
//! The layer changes no title texture's
//! layout for a use that mirrors a title command (a draw's targets, a
//! table's views, a copy, a clear, a resolve): the title recorded the
//! layout each needs. A host texture named by enhanced barriers is named by
//! no legacy `ResourceBarrier` (the specification allows the two on one
//! texture only through the common state): a legacy transition of the
//! title's is recorded as the texture barrier it stands for
//! ([`title_transition`]), its other legacy barriers of a texture name no
//! resource (`crate::list` `host_barrier`). The layer's own textures (a
//! depth texture's twins, an object at a loaded handle,
//! `crate::resource::HostTexture::rest`) keep legacy states, and an entry
//! of the title's that names one is not passed.
//!
//! An entry is translated by itself, so the layout before one entry is the
//! layout after the entry before it without the layer keeping any
//! ([`side`]):
//! - SHADER_RESOURCE becomes GENERIC_READ, and an access SHADER_RESOURCE
//!   in a read layout also has COPY_SOURCE, its sync COPY: a texture the
//!   title's shaders read is one the layer's copies read too (frame
//!   generation's copies of the upscaler's inputs, a cast view's copy),
//!   with no barrier of the layer's. A list cannot bracket such a read: it
//!   does not know the layout a texture has at its start.
//! - Layout 31, the back buffer handed to the display (state 22), becomes
//!   the common layout with any access: the layer reads the frame from it
//!   there (`crate::host` `present`).
//! - UNORDERED_ACCESS on a depth texture becomes the common layout with
//!   any access. The host gives a depth texture no unordered access: the
//!   shaders write its colour twin (`crate::resource::Twin`), and the
//!   common layout holds the reads and writes of the copies between the
//!   two, which stand at these entries: behind one that enters the layout
//!   the depth texture is copied to the twin, ahead of one that leaves it
//!   the twin to the depth texture ([`Read::twins`]). The entry's sync
//!   and access are also passed as a global barrier, which orders the
//!   twin's writes and reads: the texture barrier does not name the twin.
//! - A texture in the alias pool's heap (`crate::poolheap`) that an entry
//!   takes out of the undefined layout with the discard flag, for shaders,
//!   is given zeros at that entry ([`taken`]): the host's discard leaves in
//!   it what the last member to use that memory wrote.
//! - Everything else, the subresource range and the flags, is the title's.
//!
//! What the layer records of its own on a title texture outside these: at
//! a submission, ahead of or behind its lists (uploads, the copy back of
//! written textures, the capture, the present), bracketed from and to the
//! layout each subresource has there ([`bracket`]), which each list's
//! entries are applied to when the list is submitted
//! (`crate::host::HostList::layouts_submitted`).
//!
//! An indirect record is ordered before its fetch by the title's barriers
//! alone, passed through, wherever they stand on the one host queue, and by
//! its waits for memory values, which need no barrier: the write a queue
//! waits for ends its `ExecuteCommandLists` call
//! (`crate::host::Host::send_groups`), the waiter's list is sent after it,
//! and D3D12 finishes and flushes a call's work at its completion
//! (DirectX-Specs `D3D12EnhancedBarriers.md`). The layer orders only what it
//! writes itself, the clamp's scratch ([`Wait::ClampAfter`]).
//!
//! With diagnostics each call and each wait of the layer's own is a line of
//! the frame dump's ops file, and the diagnostics report counts them.

use windows::Win32::Graphics::Direct3D12::{
    D3D12_GLOBAL_BARRIER, D3D12_RENDER_TARGET_VIEW_DESC, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION,
    D3D12_TEXTURE_BARRIER, ID3D12DescriptorHeap, ID3D12GraphicsCommandList, ID3D12GraphicsCommandList7, ID3D12Resource,
};
use windows::core::Interface;

use crate::host::HostList;

// D3D12_BARRIER_SYNC bits.
pub(crate) const SYNC_NONE: u32 = 0;
pub(crate) const SYNC_ALL: u32 = 0x1;
const SYNC_DRAW: u32 = 0x2;
pub(crate) const SYNC_INDEX_INPUT: u32 = 0x4;
const SYNC_DEPTH_STENCIL: u32 = 0x20;
pub(crate) const SYNC_COMPUTE_SHADING: u32 = 0x80;
pub(crate) const SYNC_COPY: u32 = 0x200;
pub(crate) const SYNC_EXECUTE_INDIRECT: u32 = 0x800;
pub(crate) const SYNC_ALL_SHADING: u32 = 0x1000;
const SYNC_NON_PIXEL_SHADING: u32 = 0x2000;
const SYNC_BUILD_RTAS: u32 = 0x80_0000;
const SYNC_COPY_RTAS: u32 = 0x100_0000;
const SYNC_SPLIT: u32 = windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT.0 as u32;

/// Consumer sync stages for graphics draws (used by [`flush_lazy_for`]).
pub(crate) const CONSUMER_GRAPHICS_SYNC: u32 = SYNC_DRAW
    | SYNC_INDEX_INPUT
    | DIRTY_VERTEX_SHADING
    | DIRTY_PIXEL_SHADING
    | SYNC_DEPTH_STENCIL
    | SYNC_RENDER_TARGET
    | SYNC_ALL_SHADING
    | SYNC_NON_PIXEL_SHADING;
/// Consumer sync stages for compute dispatches (used by [`flush_lazy_for`]).
pub(crate) const CONSUMER_COMPUTE_SYNC: u32 =
    SYNC_COMPUTE_SHADING | SYNC_ALL_SHADING | SYNC_NON_PIXEL_SHADING;

/// Producer execution/write stage bits tracked by [`HostList`] when
/// `LARP_LAZY_BARRIERS=1` (matches `D3D12_BARRIER_SYNC` bit positions).
pub(crate) const DIRTY_INDEX_INPUT: u32 = SYNC_INDEX_INPUT;
pub(crate) const DIRTY_VERTEX_SHADING: u32 = 0x8;
pub(crate) const DIRTY_PIXEL_SHADING: u32 = 0x10;
pub(crate) const DIRTY_DEPTH_STENCIL: u32 = SYNC_DEPTH_STENCIL;
pub(crate) const DIRTY_RENDER_TARGET: u32 = SYNC_RENDER_TARGET;
pub(crate) const DIRTY_COMPUTE_SHADING: u32 = SYNC_COMPUTE_SHADING;
pub(crate) const DIRTY_RAYTRACING: u32 = 0x100;
pub(crate) const DIRTY_COPY: u32 = SYNC_COPY;
pub(crate) const DIRTY_RESOLVE: u32 = 0x400;
pub(crate) const DIRTY_EMIT_RTAS: u32 = 0x4000;
pub(crate) const DIRTY_CLEAR_UAV: u32 = 0x8000;
pub(crate) const DIRTY_BUILD_RTAS: u32 = SYNC_BUILD_RTAS;
pub(crate) const DIRTY_COPY_RTAS: u32 = SYNC_COPY_RTAS;
/// The fetch of an indirect execution's arguments (`ExecuteIndirect`).
pub(crate) const DIRTY_EXECUTE_INDIRECT: u32 = SYNC_EXECUTE_INDIRECT;

/// A draw's stages, the read of its index buffer among them: a barrier may
/// name that read alone as what it waits for ([`expand_sync_before`]).
pub(crate) const DIRTY_DRAW: u32 = DIRTY_INDEX_INPUT
    | DIRTY_VERTEX_SHADING
    | DIRTY_PIXEL_SHADING
    | DIRTY_DEPTH_STENCIL
    | DIRTY_RENDER_TARGET;
pub(crate) const DIRTY_ALL: u32 = DIRTY_DRAW
    | DIRTY_EXECUTE_INDIRECT
    | DIRTY_COMPUTE_SHADING
    | DIRTY_RAYTRACING
    | DIRTY_COPY
    | DIRTY_RESOLVE
    | DIRTY_EMIT_RTAS
    | DIRTY_CLEAR_UAV
    | DIRTY_BUILD_RTAS
    | DIRTY_COPY_RTAS;
/// Producer stages that may write a buffer via UAV (including `ClearUnorderedAccessView`).
const DIRTY_UAV: u32 = DIRTY_VERTEX_SHADING
    | DIRTY_PIXEL_SHADING
    | DIRTY_COMPUTE_SHADING
    | DIRTY_RAYTRACING
    | DIRTY_CLEAR_UAV;
// D3D12_BARRIER_ACCESS bits.
pub(crate) const ACCESS_COMMON: u32 = 0;
pub(crate) const ACCESS_CONSTANT_BUFFER: u32 = 0x2;
pub(crate) const ACCESS_UNORDERED_ACCESS: u32 = 0x10;
const ACCESS_DEPTH_STENCIL_WRITE: u32 = 0x20;
pub(crate) const ACCESS_SHADER_RESOURCE: u32 = 0x80;
pub(crate) const ACCESS_INDIRECT_ARGUMENT: u32 = 0x200;
pub(crate) const ACCESS_COPY_DEST: u32 = 0x400;
pub(crate) const ACCESS_COPY_SOURCE: u32 = 0x800;
const ACCESS_RTAS_READ: u32 = 0x4000;
const ACCESS_RTAS_WRITE: u32 = 0x8000;
const ACCESS_RESOLVE_DEST: u32 = 0x1000;
const ACCESS_RESOLVE_SOURCE: u32 = 0x2000;
const ACCESS_STREAM_OUTPUT: u32 = 0x100;
pub(crate) const ACCESS_NO_ACCESS: u32 = 0x8000_0000;

// Buffer reads in the title mapping: vertex, constant, index, shader,
// indirect, copy and resolve source. Texture-only bits are not evidence
// of a buffer read. COMMON is zero and must be excluded on each side.
const PURE_READ_ACCESSES: u32 =
    0x1 | 0x2 | 0x4 | ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT | ACCESS_COPY_SOURCE | ACCESS_RESOLVE_SOURCE;

#[inline]
fn is_pure_read_access(access: u32) -> bool {
    access != ACCESS_COMMON && access & !PURE_READ_ACCESSES == 0
}
// D3D12_BARRIER_LAYOUT values; 31 is the console's for a back buffer handed
// to the display.
pub(crate) const LAYOUT_UNDEFINED: u32 = u32::MAX;
pub(crate) const LAYOUT_COMMON: u32 = 0;
pub(crate) const LAYOUT_GENERIC_READ: u32 = 1;
pub(crate) const LAYOUT_RENDER_TARGET: u32 = 2;
pub(crate) const LAYOUT_UNORDERED_ACCESS: u32 = 3;
const LAYOUT_DEPTH_STENCIL_WRITE: u32 = 4;
const LAYOUT_DEPTH_STENCIL_READ: u32 = 5;
pub(crate) const LAYOUT_SHADER_RESOURCE: u32 = 6;
pub(crate) const LAYOUT_COPY_SOURCE: u32 = 7;
pub(crate) const LAYOUT_COPY_DEST: u32 = 8;
const LAYOUT_RESOLVE_SOURCE: u32 = 9;
const LAYOUT_RESOLVE_DEST: u32 = 10;
const LAYOUT_SHADING_RATE_SOURCE: u32 = 11;
pub(crate) const LAYOUT_DIRECT_GENERIC_READ: u32 = 19;
const LAYOUT_DIRECT_UNORDERED_ACCESS: u32 = 20;
const LAYOUT_DIRECT_COPY_SOURCE: u32 = 22;
const LAYOUT_DIRECT_COPY_DEST: u32 = 23;
const LAYOUT_DISPLAYED: u32 = 31;

/// The sync bits the title's sync mapping gives (`gctx_state_code_to_barrier_sync`
/// 0x144E3A780; the title's global barrier ORs pending ones): ALL,
/// DRAW, INDEX_INPUT, VERTEX_SHADING, PIXEL_SHADING, DEPTH_STENCIL, RENDER_TARGET,
/// COMPUTE_SHADING, COPY, RESOLVE, EXECUTE_INDIRECT, ALL_SHADING.
const SYNC_IMAGE: u32 = 0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | 0x200 | 0x400 | 0x800 | 0x1000;
/// The access bits its access mapping gives (`gctx_state_code_to_barrier_access`
/// 0x144E3A820); NO_ACCESS only alone.
const ACCESS_IMAGE: u32 =
    0x1 | 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80 | ACCESS_STREAM_OUTPUT | 0x200 | 0x400 | 0x800 | 0x1000 | ACCESS_RESOLVE_SOURCE | 0x10000;

/// The accesses each texture layout allows, for the layouts no other
/// contains (the specification's "Layout Access Compatibility", a direct
/// queue's): COMMON (SHADER_RESOURCE, COPY_DEST, COPY_SOURCE,
/// UNORDERED_ACCESS), GENERIC_READ (SHADER_RESOURCE, COPY_SOURCE,
/// DEPTH_STENCIL_READ, RESOLVE_SOURCE, SHADING_RATE_SOURCE), RENDER_TARGET,
/// DEPTH_STENCIL_WRITE (with DEPTH_STENCIL_READ), RESOLVE_DEST. The other
/// access bits are a buffer's, which has no layout.
const LAYOUTS: [u32; 5] = [
    0x80 | 0x400 | 0x800 | 0x10,
    0x80 | 0x800 | 0x40 | ACCESS_RESOLVE_SOURCE | 0x10000,
    0x8,
    0x20 | 0x40,
    0x1000,
];

/// The most groups a title call has (its batch holds 256), and records of
/// one kind (1,024).
pub(crate) const MOST_GROUPS: u32 = 256;
pub(crate) const MOST_RECORDS: u32 = 1024;

const GROUP_TEXTURE: u32 = 1;
const GROUP_BUFFER: u32 = 2;

/// `D3D12_BARRIER_GROUP` as the title builds it.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Group {
    pub(crate) kind: u32,
    pub(crate) count: u32,
    pub(crate) records: *const u8,
}

/// A group's record size by kind, and where in a record the resource it
/// names is (a global barrier names none); `None` for a kind not known.
pub(crate) fn record_layout(kind: u32) -> Option<(usize, Option<usize>)> {
    match kind {
        0 => Some((size_of::<Global>(), None)),
        GROUP_TEXTURE => Some((size_of::<TextureRecord>(), Some(std::mem::offset_of!(TextureRecord, resource)))),
        GROUP_BUFFER => Some((size_of::<BufferRecord>(), Some(std::mem::offset_of!(BufferRecord, resource)))),
        _ => None,
    }
}

/// `D3D12_BUFFER_BARRIER`.
#[derive(Clone, Copy)]
#[repr(C)]
struct BufferRecord {
    sync: [u32; 2],
    access: [u32; 2],
    resource: usize,
    offset: u64,
    size: u64,
}

/// `D3D12_TEXTURE_BARRIER`, with its `D3D12_BARRIER_SUBRESOURCE_RANGE`
/// (first mip, mips, first slice, slices, first plane, planes).
#[repr(C)]
#[derive(Clone, Copy)]
struct TextureRecord {
    sync: [u32; 2],
    access: [u32; 2],
    layout: [u32; 2],
    resource: usize,
    sub: [u32; 6],
    flags: u32,
    _pad: u32,
}
/// A texture barrier's first mip level when it names every subresource.
const ALL_SUBRESOURCES: u32 = u32::MAX;
const _: () = assert!(size_of::<Group>() == 16);
const _: () = assert!(size_of::<BufferRecord>() == 40);
const _: () = assert!(size_of::<TextureRecord>() == 64);
const _: () = assert!(size_of::<Global>() == size_of::<D3D12_GLOBAL_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<D3D12_TEXTURE_BARRIER>());
const _: () = assert!(size_of::<Texture>() == size_of::<TextureRecord>());

/// A texture barrier on a host texture (`D3D12_TEXTURE_BARRIER`'s layout):
/// sync, access and layout before and after, the texture (borrowed: whoever
/// records the barrier holds it), the subresource range (an index with no
/// mip count, all of them for `u32::MAX`; or first mip, mips, first slice,
/// slices, first plane, planes) and the flags (1: discard).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Texture {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
    pub(crate) layout: [u32; 2],
    resource: *mut core::ffi::c_void,
    pub(crate) sub: [u32; 6],
    pub(crate) flags: u32,
}

/// Both layouts allow shader reads, but only the direct one allows depth reads.
/// They are distinct even when the title mentions only the shared access.
pub(crate) fn generic_read(layout: u32) -> bool {
    matches!(layout, LAYOUT_GENERIC_READ | LAYOUT_DIRECT_GENERIC_READ)
}

/// Move one plane/mip/slice to the incoming layout named by a title barrier.
/// `(sync, access)` is the consumer barrier's before-side so sequential
/// barriers stay compatible (`SYNC_NONE` is widened to `SYNC_ALL`/`ACCESS_COMMON`).
/// The recording list holds the texture through submission.
pub(crate) fn read_bridge(
    texture: &ID3D12Resource,
    index: u32,
    actual: u32,
    expected: u32,
    (sync, access): (u32, u32),
) -> Option<Texture> {
    // NONE starts a new execution scope, or is widened on the consumer too.
    let (sync, access) = if sync == SYNC_NONE { (SYNC_ALL, ACCESS_COMMON) } else { (sync, access) };
    (actual != expected && generic_read(actual) && generic_read(expected)).then(|| Texture {
        sync: [SYNC_ALL, sync],
        access: [ACCESS_COMMON, access],
        layout: [actual, expected],
        resource: texture.as_raw(),
        sub: [index, 0, 0, 0, 0, 0],
        flags: 0,
    })
}

/// Every subresource of a texture, as a barrier's range.
pub(crate) const WHOLE: [u32; 6] = [ALL_SUBRESOURCES, 0, 0, 0, 0, 0];

/// The title layouts in which the title writes a texture (target,
/// unordered access, depth write, copy and resolve destination, the direct
/// queue's of these): a list whose entry takes a texture to one names it
/// as written for the order between the host queues
/// (`crate::host::HostList::stated_batch`).
fn written_layout(layout: u32) -> bool {
    matches!(layout, 2 | 3 | 4 | 8 | 10 | 20 | 23)
}

/// Where a title entry leaves a depth texture with a twin
/// ([`crate::twinsides`]), by the host `layout` after it and whether the title's
/// is one it writes in ([`written_layout`]: unordered access is the common layout
/// on the host for such a texture, [`side`]).
pub(crate) fn twin_after(layout: u32, written: bool) -> crate::twinsides::After {
    use crate::twinsides::After;
    match layout {
        LAYOUT_COMMON if written => After::UnorderedAccess,
        LAYOUT_GENERIC_READ
        | LAYOUT_DIRECT_GENERIC_READ
        | LAYOUT_DEPTH_STENCIL_READ
        | LAYOUT_SHADER_RESOURCE
        | LAYOUT_COPY_SOURCE
        | LAYOUT_DIRECT_COPY_SOURCE
        | LAYOUT_RESOLVE_SOURCE => After::ReadOnly,
        _ => After::Other,
    }
}

/// One side of a title texture entry on the host: the layout, access and
/// sync of the title's `(layout, access, sync)` (the module's notes say why
/// each). `depth_unordered`: the texture is a depth texture the title also
/// asks unordered access for.
fn side(layout: u32, access: u32, sync: u32, depth_unordered: bool) -> (u32, u32, u32) {
    side_with_copy(layout, access, sync, depth_unordered, true)
}

fn side_with_copy(layout: u32, access: u32, sync: u32, depth_unordered: bool, widen: bool) -> (u32, u32, u32) {
    // (ALL names every stage: no other bit goes with it. NONE goes with no
    // access.)
    let with_copy = |sync: u32| if sync & SYNC_ALL != 0 || sync == SYNC_NONE { sync } else { sync | SYNC_COPY };
    let (layout, access, sync) = match layout {
        LAYOUT_DISPLAYED => (LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL),
        LAYOUT_UNORDERED_ACCESS if depth_unordered => {
            if access == ACCESS_NO_ACCESS {
                (LAYOUT_COMMON, access, sync)
            } else {
                (LAYOUT_COMMON, ACCESS_COMMON, with_copy(sync))
            }
        }
        LAYOUT_SHADER_RESOURCE | LAYOUT_GENERIC_READ | LAYOUT_DIRECT_GENERIC_READ => {
            let layout = if layout == LAYOUT_SHADER_RESOURCE { LAYOUT_GENERIC_READ } else { layout };
            if widen && access != ACCESS_NO_ACCESS && access & ACCESS_SHADER_RESOURCE != 0 {
                (layout, access | ACCESS_COPY_SOURCE, with_copy(sync))
            } else {
                (layout, access, sync)
            }
        }
        _ => (layout, access, sync),
    };
    // The enhanced-barrier spec requires NONE to pair with NO_ACCESS and
    // ALL to stand alone. Widen malformed title scopes conservatively.
    let sync = if sync & SYNC_ALL != 0 || (sync == SYNC_NONE && access != ACCESS_NO_ACCESS) {
        SYNC_ALL
    } else {
        sync
    };
    (layout, access, sync)
}

/// The after-side of a title texture entry on the host.
///
/// `SyncAfter = NONE` forbids even a copy of the subresource later in the
/// same `ExecuteCommandLists` call (Debug Layer ID 1417). Submission cuts can
/// separate lists, not commands already recorded in one list: for example,
/// [`title_groups`] records a depth-to-UAV twin copy *after* the title's
/// barrier, reading the original depth texture. Keep a defined destination
/// accessible to such work. Do not turn an UNDEFINED discard into an access.
/// Return the terminal bit separately: allowing an in-list copy must not
/// allow a later list to reuse this texture in the same execution scope.
#[cfg(test)]
fn after_side(layout: u32, access: u32, sync: u32, depth_unordered: bool) -> ((u32, u32, u32), bool) {
    finish_side(side(layout, access, sync, depth_unordered))
}

#[cfg(test)]
fn finish_side((layout, access, sync): (u32, u32, u32)) -> ((u32, u32, u32), bool) {
    finish_side_with((layout, access, sync), true)
}

fn finish_side_with((layout, access, sync): (u32, u32, u32), widen_none: bool) -> ((u32, u32, u32), bool) {
    let terminal = sync == SYNC_NONE;
    let native = if layout != LAYOUT_UNDEFINED && terminal {
        if widen_none {
            (layout, ACCESS_COMMON, SYNC_ALL)
        } else {
            (layout, ACCESS_NO_ACCESS, SYNC_NONE)
        }
    } else {
        (layout, access, sync)
    };
    (native, terminal)
}

/// Whether the next list must start a new `ExecuteCommandLists` call (Debug
/// Layer ID 1417). Each entry names a host copy and its before/after NONE
/// sides; an ordinary access has neither. Compare the whole list against
/// the *previous* lists before adding any of its own accesses. Texture uses
/// need not specify a subresource, so the cut is conservative per host copy.
/// The new scope remembers every access, including a read with no barrier.
///
/// `named` names each host copy once (a list's uses are keyed by it, the
/// copy back's sources are listed once each): an entry found in the scope is
/// then a previous list's, so one pass can look and add together. One named
/// twice could only end a scope early, never miss an end.
pub(crate) fn scope_cut(
    scope: &mut std::collections::HashMap<usize, bool, impl std::hash::BuildHasher>,
    named: impl IntoIterator<Item = (usize, bool, bool), IntoIter: Clone>,
) -> bool {
    use std::collections::hash_map::Entry;
    let named = named.into_iter();
    debug_assert!(
        {
            let mut seen = std::collections::HashSet::new();
            named.clone().all(|(t, ..)| seen.insert(t))
        },
        "a list names a host copy twice"
    );
    for (t, before_none, after_none) in named.clone() {
        let ends = match scope.entry(t) {
            Entry::Occupied(mut previous) => {
                let ends = *previous.get() || before_none;
                *previous.get_mut() |= after_none;
                ends
            }
            Entry::Vacant(new) => {
                new.insert(after_none);
                false
            }
        };
        if ends {
            // The new scope holds this list's accesses alone: what this
            // pass added so far goes with the old one.
            scope.clear();
            for (t, _, after_none) in named {
                *scope.entry(t).or_insert(false) |= after_none;
            }
            return true;
        }
    }
    false
}

/// The layout a title texture's host texture is made in for the layout the
/// title creates it with ([`side`]'s; a texture the title creates in no
/// layout, a member of its alias pool, in the common one: the first
/// barrier that names it leaves UNDEFINED, which any layout may be left
/// as).
pub(crate) fn made_in(layout: u32, depth_unordered: bool) -> u32 {
    match side(layout, ACCESS_COMMON, SYNC_ALL, depth_unordered).0 {
        LAYOUT_UNDEFINED => LAYOUT_COMMON,
        layout => layout,
    }
}

/// A legacy resource state the title creates a texture in, as the layout
/// the enhanced barriers specification gives a texture created in it.
pub(crate) fn state_layout(state: u32) -> u32 {
    match crate::host::texture_state(state) {
        0 => LAYOUT_COMMON,
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        0x20 => LAYOUT_DEPTH_STENCIL_READ,
        0x40 | 0x80 | 0xc0 => LAYOUT_SHADER_RESOURCE,
        0x400 => LAYOUT_COPY_DEST,
        0x800 => LAYOUT_COPY_SOURCE,
        0x1000 => LAYOUT_RESOLVE_DEST,
        0x2000 => LAYOUT_RESOLVE_SOURCE,
        0x100_0000 => LAYOUT_SHADING_RATE_SOURCE,
        // Several read states together: with the depth read, the direct
        // queue's (every host queue is one), which holds it.
        state if state & 0x20 != 0 => LAYOUT_DIRECT_GENERIC_READ,
        _ => LAYOUT_GENERIC_READ,
    }
}

/// Whether a texture in host layout `layout` may be used with `access`
/// (one of COPY_SOURCE, COPY_DEST, SHADER_RESOURCE) with no change of
/// layout, by the specification's table of the accesses each layout is
/// compatible with.
pub(crate) fn holds(layout: u32, access: u32) -> bool {
    match access {
        ACCESS_SHADER_RESOURCE => matches!(layout, 0 | 1 | 6 | 18 | 19 | 21),
        ACCESS_COPY_SOURCE => matches!(layout, 0 | 1 | 7 | 18 | 19 | 22),
        ACCESS_COPY_DEST => matches!(layout, 0 | 8 | 18 | 23),
        _ => false,
    }
}

/// Visit just the flattened indices covered by a host barrier in plane order.
pub(crate) fn for_subresources(shape: [u32; 3], sub: [u32; 6], mut visit: impl FnMut(u32)) {
    let [mips, slices, planes] = shape;
    let Some(total) = mips.checked_mul(slices).and_then(|n| n.checked_mul(planes)) else {
        return;
    };
    if sub[1] == 0 {
        if sub[0] == u32::MAX {
            (0..total).for_each(visit);
        } else if sub[0] < total {
            visit(sub[0]);
        }
        return;
    }
    let range = |at: usize, limit| sub[at]..sub[at].saturating_add(sub[at + 1]).min(limit);
    for plane in range(4, planes) {
        for slice in range(2, slices) {
            for mip in range(0, mips) {
                visit((plane * slices + slice) * mips + mip);
            }
        }
    }
}

/// Whether `D3D12_BARRIER_SUBRESOURCE_RANGE` `sub` covers flattened
/// `subresource` on a texture of `shape = [mips, slices, planes]`.
pub(crate) fn subresource_in_range(shape: [u32; 3], sub: [u32; 6], subresource: u32) -> bool {
    let [mips, slices, planes] = shape;
    let Some(total) = mips.checked_mul(slices).and_then(|n| n.checked_mul(planes)) else {
        return false;
    };
    if subresource >= total {
        return false;
    }
    if sub[1] == 0 {
        return sub[0] == u32::MAX || sub[0] == subresource;
    }
    let mip = subresource % mips;
    let slice = (subresource / mips) % slices;
    let plane = subresource / (mips * slices);
    mip >= sub[0]
        && mip < sub[0].saturating_add(sub[1])
        && slice >= sub[2]
        && slice < sub[2].saturating_add(sub[3])
        && plane >= sub[4]
        && plane < sub[4].saturating_add(sub[5])
}

/// The layout the last of the barrier entries `(sub, layout)`, in recording
/// order, that covers flattened `subresource` leaves it in: `None` where
/// none does.
pub(crate) fn stated_subresource_layout(
    shape: [u32; 3],
    entries: impl IntoIterator<Item = ([u32; 6], u32)>,
    subresource: u32,
) -> Option<u32> {
    let covering = entries.into_iter().filter(|&(sub, _)| subresource_in_range(shape, sub, subresource));
    covering.last().map(|(_, layout)| layout)
}

/// Resolves the current host layout of flattened `subresource` starting from
/// `initial` and applying barrier `(sub, layout)` entries in recording order.
pub(crate) fn resolve_subresource_layout(
    shape: [u32; 3],
    initial: u32,
    entries: impl IntoIterator<Item = ([u32; 6], u32)>,
    subresource: u32,
) -> Option<u32> {
    let [mips, slices, planes] = shape;
    let total = mips.checked_mul(slices)?.checked_mul(planes)?;
    if subresource >= total {
        return None;
    }
    Some(stated_subresource_layout(shape, entries, subresource).unwrap_or(initial))
}

/// The texture barriers that take host texture `texture` of a title
/// texture, at a submission (ahead of or behind its lists: the layouts it
/// has are those of the lists submitted, `HostTexture::layouts`), to a
/// layout in which a list of the layer's may use it with `access`
/// ([`ACCESS_COPY_SOURCE`], [`ACCESS_COPY_DEST`] or, for a shader of the
/// layer's that reads it, [`ACCESS_SHADER_RESOURCE`]), and those that take
/// it back: none for a subresource whose layout holds the access. One in
/// no layout (the title's last barrier left it UNDEFINED) is taken from
/// and back to UNDEFINED with no access, as the specification asks.
pub(crate) fn bracket(texture: &crate::resource::HostTexture, access: u32) -> (Vec<Texture>, Vec<Texture>) {
    let (there, back, _) = bracket_for_queue(texture, access);
    (there, back)
}

/// Include queue compatibility even for subresources that need no transition.
pub(crate) fn bracket_for_queue(texture: &crate::resource::HostTexture, access: u32) -> (Vec<Texture>, Vec<Texture>, bool) {
    let mut layouts = texture.layouts();
    let mut compute = true;
    // Readable ranges still constrain the queue. Filter the snapshot in
    // place so both outputs have an exact size without repeating holds.
    layouts.retain(|&(_, layout)| {
        compute &= compute_layout(layout);
        !holds(layout, access)
    });
    let mut there = Vec::with_capacity(layouts.len());
    let mut back = Vec::with_capacity(layouts.len());
    for (sub, layout) in layouts {
        let [to, from] = around(&texture.texture, sub, layout, access);
        there.push(to);
        back.push(from);
    }
    #[cfg(feature = "diagnostics")]
    stats::add(stats::BRACKETS, there.len() as u64);
    (there, back, compute)
}

/// The two barriers that take the subresources `sub` of `texture` from
/// `layout` to the layout of `access` ([`ACCESS_COPY_SOURCE`],
/// [`ACCESS_COPY_DEST`], [`ACCESS_SHADER_RESOURCE`] or, for a compute
/// shader of the layer's that writes it, [`ACCESS_UNORDERED_ACCESS`]) and
/// back.
pub(crate) fn around(texture: &ID3D12Resource, sub: [u32; 6], layout: u32, access: u32) -> [Texture; 2] {
    around_raw(texture.as_raw(), sub, layout, access)
}

/// [`around`] for the host texture at `resource`, which the caller holds.
fn around_raw(resource: *mut core::ffi::c_void, sub: [u32; 6], layout: u32, access: u32) -> [Texture; 2] {
    let (to, used) = match access {
        ACCESS_COPY_DEST => (LAYOUT_COPY_DEST, SYNC_COPY),
        ACCESS_SHADER_RESOURCE => (LAYOUT_SHADER_RESOURCE, SYNC_ALL_SHADING),
        ACCESS_UNORDERED_ACCESS => (LAYOUT_UNORDERED_ACCESS, SYNC_COMPUTE_SHADING),
        _ => (LAYOUT_COPY_SOURCE, SYNC_COPY),
    };
    // (UNDEFINED holds no access, and is left and entered with no sync.)
    let (sync, held) = if layout == LAYOUT_UNDEFINED { (SYNC_NONE, ACCESS_NO_ACCESS) } else { (SYNC_ALL, ACCESS_COMMON) };
    [
        Texture { sync: [sync, used], access: [held, access], layout: [layout, to], resource, sub, flags: 0 },
        Texture { sync: [used, sync], access: [access, held], layout: [to, layout], resource, sub, flags: 0 },
    ]
}

/// The barriers ahead of and behind an alias copy's write of `texture`, the host texture of a view
/// the title placed in another's memory (`crate::texture::alias`). It stays in the common layout,
/// which holds both the write and a shader's read but orders neither: a list ahead in the same
/// submission, or this one before the source was written again, may have read it, and the title's
/// shaders read it next. The title has no barrier for it: on the console the two are one memory.
/// (ALL with COMMON is legal on every kind of list.)
pub(crate) fn around_alias_write(texture: &ID3D12Resource) -> [Texture; 2] {
    let ahead = Texture {
        sync: [SYNC_ALL, SYNC_COPY],
        access: [ACCESS_COMMON, ACCESS_COPY_DEST],
        layout: [LAYOUT_COMMON, LAYOUT_COMMON],
        resource: texture.as_raw(),
        sub: WHOLE,
        flags: 0,
    };
    let behind = Texture { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_DEST, ACCESS_COMMON], ..ahead };
    [ahead, behind]
}

#[test]
fn an_alias_write_waits_for_earlier_reads_and_is_seen_by_later_ones() {
    use windows::Win32::Graphics::Direct3D12::*;

    let texture = crate::host::pix_test_support::mock_resource();
    let sides = around_alias_write(&texture).map(|b| {
        assert_eq!((b.resource, b.sub[0], b.flags), (texture.as_raw(), u32::MAX, 0));
        // No barrier of the title's names the texture: it must stay in the common layout.
        assert_eq!(b.layout.map(|l| D3D12_BARRIER_LAYOUT(l as i32)), [D3D12_BARRIER_LAYOUT_COMMON; 2]);
        (b.sync.map(|s| D3D12_BARRIER_SYNC(s as i32)), b.access.map(|a| D3D12_BARRIER_ACCESS(a as i32)))
    });
    let (all, copy) = (D3D12_BARRIER_SYNC_ALL, D3D12_BARRIER_SYNC_COPY);
    let (any, dest) = (D3D12_BARRIER_ACCESS_COMMON, D3D12_BARRIER_ACCESS_COPY_DEST);
    assert_eq!(sides, [([all, copy], [any, dest]), ([copy, all], [dest, any])]);
}

/// What a compute shader of the layer's needs before it reads a title
/// texture that is in some layout ([`classify_compute_read`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadBracket {
    /// The layout holds the read: no change of layout.
    AlreadyReadable,
    /// The read needs another layout: the one the texture is in, to come
    /// back to, and the access the title has it in that layout for.
    Transition { before_layout: u32, before_access: u32 },
}

/// How a compute shader in a list of a direct queue can read a colour
/// texture that is in host layout `layout`. `None`: not at all, the caller
/// goes without the texture. That is no layout (UNDEFINED: the texture holds
/// nothing), the two depth layouts (a depth plane in use as one, no colour
/// texture's), the shading rate's, the other queues' and any unknown value.
/// (PRESENT is the common layout's other name.)
pub(crate) fn classify_compute_read(layout: u32) -> Option<ReadBracket> {
    if holds(layout, ACCESS_SHADER_RESOURCE) {
        return Some(ReadBracket::AlreadyReadable);
    }
    let before_access = match layout {
        LAYOUT_RENDER_TARGET => ACCESS_RENDER_TARGET,
        LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS => ACCESS_UNORDERED_ACCESS,
        LAYOUT_COPY_SOURCE | LAYOUT_DIRECT_COPY_SOURCE => ACCESS_COPY_SOURCE,
        LAYOUT_COPY_DEST | LAYOUT_DIRECT_COPY_DEST => ACCESS_COPY_DEST,
        LAYOUT_RESOLVE_SOURCE => ACCESS_RESOLVE_SOURCE,
        LAYOUT_RESOLVE_DEST => ACCESS_RESOLVE_DEST,
        _ => return None,
    };
    Some(ReadBracket::Transition { before_layout: layout, before_access })
}

/// The two barriers around a dispatch of the layer's that reads the first
/// subresource of title texture `texture` through a shader resource view of
/// it alone, inside a list: `layout` is the layout that subresource has at
/// that point, which the second barrier puts back. The caller must know it
/// for certain: inside a title's list by that list's own barriers
/// (`HostList::own_layout_of`) or draws, in a list recorded at its
/// submission by the lists submitted ahead of it. A layout only submitted
/// lists stated is none of these while the list still records: a list not
/// submitted yet may leave it, and a barrier naming it is wrong on the card
/// and puts the texture back where it no longer was. For [`record_global`],
/// ahead of and behind the dispatch. `None` where the read cannot be had: a
/// layout [`classify_compute_read`] refuses, or a texture
/// [`takes_compute_read`] does.
///
/// A layout that holds the read gets its two barriers as well, which keep
/// it: the title's barrier into that layout ordered its writes against the
/// stages of its own that read the texture, which may be the pixel shaders
/// alone, and its next barrier out of it waits for those alone.
pub(crate) fn bracket_compute_read(texture: &crate::resource::HostTexture, layout: u32) -> Option<[Texture; 2]> {
    if !takes_compute_read(texture) {
        return None;
    }
    let sub = if texture.shape() == [1, 1, 1] { WHOLE } else { [0; 6] };
    compute_read_raw(texture.texture.as_raw(), sub, layout)
}

/// Whether a compute shader of the layer's may read title texture `texture`
/// in a layout that holds the read: not one made without shader access, nor
/// one of the layer's own (`HostTexture::rest`), which is in legacy states
/// and is moved by them (`HostList::uses`).
pub(crate) fn takes_compute_read(texture: &crate::resource::HostTexture) -> bool {
    const DENY_SHADER_RESOURCE: u32 = 0x8;
    texture.rest().is_none() && texture.flags() & DENY_SHADER_RESOURCE == 0
}

/// The global barriers ahead of and behind a dispatch of the layer's that
/// reads title textures in layouts that hold the read: what wrote them is
/// done and seen before the dispatch, and the dispatch before what follows.
/// They name no layout, so they are right whatever lists not submitted yet
/// do to the textures, as long as the layout each is in on the card holds
/// the read.
///
/// The read is named by its sync alone in the first: D3D12 takes no access
/// but any after any ([`Global::global_takes`]).
pub(crate) fn global_compute_read() -> [Global; 2] {
    [
        Global { sync: [SYNC_ALL, SYNC_COMPUTE_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] },
        Global { sync: [SYNC_COMPUTE_SHADING, SYNC_ALL], access: [ACCESS_SHADER_RESOURCE, ACCESS_COMMON] },
    ]
}

/// One `Barrier` call of the global barrier `global` (none for a pass that
/// reads no texture of the title's) and the texture barriers `textures` (none
/// is fine) into `list`.
pub(crate) fn record_global(list: &HostList, global: Option<&Global>, textures: &[Texture]) {
    flush_lazy(list);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    other_barrier(list);
    record_global_on(&list.list7, global, textures);
    if let (Some(lazy), Some(&g)) = (&list.pending_barriers.lazy, global) {
        lazy.clear_drained_global(g);
    }
}

/// [`record_global`] into a list of the layer's own, which no title list
/// answers for.
pub(crate) fn record_global_on(list7: &ID3D12GraphicsCommandList7, global: Option<&Global>, textures: &[Texture]) {
    record(list7, global.map_or(&[], std::slice::from_ref), textures);
}

/// [`bracket_compute_read`] for the subresources `sub` of the host texture
/// at `resource`, which the caller holds.
pub(crate) fn compute_read_raw(resource: *mut core::ffi::c_void, sub: [u32; 6], layout: u32) -> Option<[Texture; 2]> {
    let (read_in, held) = match classify_compute_read(layout)? {
        // (Any access the layout holds: in the common one that is a write
        // too.)
        ReadBracket::AlreadyReadable => (layout, ACCESS_COMMON),
        ReadBracket::Transition { before_access, .. } => (LAYOUT_SHADER_RESOURCE, before_access),
    };
    let there = Texture {
        sync: [SYNC_ALL, SYNC_COMPUTE_SHADING],
        access: [held, ACCESS_SHADER_RESOURCE],
        layout: [layout, read_in],
        resource,
        sub,
        flags: 0,
    };
    let swap = |[before, after]: [u32; 2]| [after, before];
    let back = Texture { sync: swap(there.sync), access: swap(there.access), layout: swap(there.layout), ..there };
    Some([there, back])
}

/// Diagnostics (the pass recorder's and the capture's copies inside a
/// title list): the two barriers around a copy out of the first
/// subresource of title texture `texture` where a command of the title's
/// in the list just used it with legacy state `last`
/// (`crate::host::HostList::last_use`), by the layout that use needs: a
/// target's, an unordered access view's, a written depth plane's. None
/// where the layout holds the copy's read: any use that reads the texture
/// through a shader's view ([`side`]), and unordered access to a depth
/// texture, which is its twin's. (Not told apart: a depth view that
/// writes the stencil plane alone, which has the depth plane in a read
/// layout; a depth view that writes no plane and is not sampled, whose
/// layout, DEPTH_STENCIL_READ, does not hold the copy's read.)
#[cfg(feature = "diagnostics")]
pub(crate) fn read_first(texture: &ID3D12Resource, last: u32, depth: bool) -> Option<[Texture; 2]> {
    let layout = match last {
        0x4 => LAYOUT_RENDER_TARGET,
        0x8 if !depth => LAYOUT_UNORDERED_ACCESS,
        0x10 => LAYOUT_DEPTH_STENCIL_WRITE,
        _ => return None,
    };
    Some(around(texture, [0, 0, 0, 0, 0, 0], layout, ACCESS_COPY_SOURCE))
}

/// The barrier that initialises the whole of `texture`, placed in a heap and
/// not used yet, and leaves it in host layout `layout`, the one it was made in
/// (`crate::poolheap::first_use`). It waits for nothing: it goes in a call of
/// its own, ahead of every list that names the texture.
pub(crate) fn discard_whole(texture: &ID3D12Resource, layout: u32) -> Texture {
    /// `D3D12_TEXTURE_BARRIER_FLAG_DISCARD`.
    const DISCARD: u32 = 1;
    Texture {
        sync: [SYNC_NONE, SYNC_ALL],
        access: [ACCESS_NO_ACCESS, ACCESS_COMMON],
        layout: [LAYOUT_UNDEFINED, layout],
        resource: texture.as_raw(),
        sub: WHOLE,
        flags: DISCARD,
    }
}

/// One `Barrier` call of the texture barriers `barriers` into `list`, a
/// list of the layer's own (nothing for none).
pub(crate) fn record_textures(list: &ID3D12GraphicsCommandList, barriers: &[Texture]) {
    if barriers.is_empty() {
        return;
    }
    match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => record(&list7, &[], barriers),
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    }
}

/// The barriers that take the whole of a depth texture from the common
/// layout to DEPTH_STENCIL_WRITE and back: around the pass that draws a
/// depth plane's twin into the plane (`crate::host::HostList::twin_out`),
/// where an entry takes the whole texture out of UNORDERED_ACCESS.
pub(crate) fn depth_written(texture: &crate::resource::HostTexture) -> [Texture; 2] {
    use windows::core::Interface;
    let resource = texture.texture.as_raw();
    let (common, write) = (LAYOUT_COMMON, LAYOUT_DEPTH_STENCIL_WRITE);
    [
        Texture {
            sync: [SYNC_ALL, SYNC_DEPTH_STENCIL],
            access: [ACCESS_COMMON, ACCESS_DEPTH_STENCIL_WRITE],
            layout: [common, write],
            resource,
            sub: WHOLE,
            flags: 0,
        },
        Texture {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
            layout: [write, common],
            resource,
            sub: WHOLE,
            flags: 0,
        },
    ]
}

/// Copyback brackets are generated by around_raw. A layout belonging to
/// graphics must be transitioned there, even for a compute writer.
pub(crate) fn compute_copy(b: &Texture) -> bool {
    compute_layouts(b.layout)
        && b.sync.iter().all(|&s| matches!(s, SYNC_NONE | SYNC_ALL | SYNC_COPY))
        && b.access.iter().all(|&a| matches!(a, ACCESS_NO_ACCESS | ACCESS_COMMON | ACCESS_COPY_SOURCE | ACCESS_COPY_DEST))
}

/// Both endpoints must be legal on the compute queue.
pub(crate) fn compute_layouts(layout: [u32; 2]) -> bool {
    layout.into_iter().all(compute_layout)
}

fn compute_layout(layout: u32) -> bool {
    matches!(layout, LAYOUT_UNDEFINED | LAYOUT_COMMON | LAYOUT_GENERIC_READ
        | LAYOUT_UNORDERED_ACCESS | LAYOUT_SHADER_RESOURCE | LAYOUT_COPY_SOURCE | LAYOUT_COPY_DEST)
}

/// Check one retained record from the deferred stream before creating
/// its native list. Discards may need a pooled texture cleared on graphics,
/// and depth twins can insert a draw even for an otherwise legal UAV scope.
pub(crate) fn compute_record(kind: u32, words: &[u64]) -> bool {
    let pair = |v: u64| [v as u32, (v >> 32) as u32];
    let [sync, access, tail @ ..] = words else { return false };
    if !compute_global(Global { sync: pair(*sync), access: pair(*access) }) {
        return false;
    }
    match (kind, tail) {
        (0 | GROUP_BUFFER, _) => true,
        (GROUP_TEXTURE, [layout, resource, ..]) => {
            let layout = pair(*layout);
            !layout.contains(&LAYOUT_UNDEFINED) && compute_layouts(layout)
                && !crate::resource::depth_and_unordered(*resource as crate::object::This)
        }
        _ => false,
    }
}

/// Required list edges of a packed barrier record. A depth read may
/// require an incoming layout bridge before any commands of its guest.
/// Texture `SYNC_NONE` and `LAYOUT_UNDEFINED` edges are cut conservatively
/// because distinct guest texture pointers may alias overlapping physical
/// memory in the pool heap (`crate::poolheap::pooled`), and host backing
/// ownership is not proven disjoint at classification time.
/// The caller retains the record's resource through translation.
pub(crate) fn guest_edges(
    kind: u32,
    words: &[u64],
    needs_bridge: impl FnOnce(usize) -> bool,
) -> Option<[bool; 2]> {
    let [sync, _, tail @ ..] = words else { return None };
    let before = *sync as u32;
    let after = (*sync >> 32) as u32;
    let split = windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT.0 as u32;
    if (before | after) & split != 0 {
        return None;
    }
    match (kind, tail) {
        (0 | GROUP_BUFFER, _) => Some([false; 2]),
        (GROUP_TEXTURE, [layout, resource, ..]) => {
            let from = *layout as u32;
            let read = generic_read(from) || from == LAYOUT_SHADER_RESOURCE;
            let bridge = read && needs_bridge(*resource as usize);
            Some([
                before == SYNC_NONE || from == LAYOUT_UNDEFINED || bridge,
                after == SYNC_NONE,
            ])
        }
        _ => None,
    }
}

#[test]
fn guest_edges_cuts_sync_none_undefined_and_depth_bridge_conservatively() {
    let sync = |a: u32, b: u32| u64::from(a) | (u64::from(b) << 32);
    // Global and buffer records carry no texture scope cuts.
    assert_eq!(
        guest_edges(0, &[sync(SYNC_ALL, SYNC_ALL), 0], |_| unreachable!()),
        Some([false, false])
    );
    assert_eq!(
        guest_edges(GROUP_BUFFER, &[sync(SYNC_ALL, SYNC_ALL), 0, 0x1000, 0, 64], |_| unreachable!()),
        Some([false, false])
    );
    // Split sync bit is rejected.
    let split = windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT.0 as u32;
    assert_eq!(guest_edges(0, &[sync(split, SYNC_ALL), 0], |_| false), None);
    // Texture with SYNC_NONE before/after or LAYOUT_UNDEFINED cuts unconditionally.
    let tex_a = 0x1234usize;
    assert_eq!(
        guest_edges(
            GROUP_TEXTURE,
            &[sync(SYNC_NONE, SYNC_ALL), 0, 0, tex_a as u64],
            |_| false,
        ),
        Some([true, false])
    );
    assert_eq!(
        guest_edges(
            GROUP_TEXTURE,
            &[sync(SYNC_ALL, SYNC_NONE), 0, 0, tex_a as u64],
            |_| false,
        ),
        Some([false, true])
    );
    assert_eq!(
        guest_edges(
            GROUP_TEXTURE,
            &[sync(SYNC_ALL, SYNC_ALL), 0, u64::from(LAYOUT_UNDEFINED), tex_a as u64],
            |_| false,
        ),
        Some([true, false])
    );
    // Depth-stencil read sets incoming cut.
    let tex_d = 0x5678usize;
    assert_eq!(
        guest_edges(
            GROUP_TEXTURE,
            &[sync(SYNC_ALL, SYNC_ALL), 0, u64::from(LAYOUT_GENERIC_READ), tex_d as u64],
            |r| r == tex_d,
        ),
        Some([true, false])
    );
}

/// Only accept global scopes expressible on the compute engine. Do not
/// erase a graphics dependency to make a barrier appear legal.
fn compute_global(g: Global) -> bool {
    const SYNC: u32 = SYNC_ALL | SYNC_COMPUTE_SHADING | SYNC_ALL_SHADING | SYNC_COPY | SYNC_EXECUTE_INDIRECT;
    const ACCESS: u32 = ACCESS_UNORDERED_ACCESS | ACCESS_SHADER_RESOURCE | ACCESS_INDIRECT_ARGUMENT
        | ACCESS_COPY_DEST | ACCESS_COPY_SOURCE;
    g.sync.iter().all(|s| s & !SYNC == 0)
        && g.access.iter().all(|&a| a == ACCESS_NO_ACCESS || a & !ACCESS == 0)
}

fn compute_scope(sync: &mut [u32; 2]) {
    for s in sync {
        if (*s & SYNC_ALL_SHADING) != 0 {
            *s = (*s & !SYNC_ALL_SHADING) | SYNC_COMPUTE_SHADING;
        }
    }
}

#[test]
fn compute_scopes_keep_copy_and_reject_graphics_dependencies() {
    let mut g = Global { sync: [SYNC_ALL_SHADING | SYNC_COPY, SYNC_EXECUTE_INDIRECT],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT] };
    assert!(compute_global(g));
    let clamp = Wait::ClampAfter.global();
    assert!(compute_global(clamp));
    assert_eq!(clamp.sync, [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT]);
    assert_eq!(clamp.access, [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT]);
    let undefined_after = u64::from(LAYOUT_UNDEFINED) << 32;
    assert!(!compute_record(GROUP_TEXTURE, &[0, 0, undefined_after, 0]));
    compute_scope(&mut g.sync);
    assert_eq!(g.sync, [SYNC_COMPUTE_SHADING | SYNC_COPY, SYNC_EXECUTE_INDIRECT]);
    assert!(!compute_global(Global { sync: [SYNC_RENDER_TARGET, SYNC_ALL], ..g }));
    assert!(!compute_global(Global { access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON], ..g }));
    let bracket = |layout| around_raw(std::ptr::null_mut(), WHOLE, layout, ACCESS_COPY_SOURCE);
    assert!(bracket(LAYOUT_SHADER_RESOURCE).iter().all(compute_copy));
    for layout in [LAYOUT_RENDER_TARGET, LAYOUT_DEPTH_STENCIL_READ, LAYOUT_DIRECT_COPY_SOURCE] {
        assert!(!bracket(layout).iter().any(compute_copy));
    }
}

/// A global barrier: sync before and after, access before and after
/// (`D3D12_GLOBAL_BARRIER`'s layout).
#[repr(C)]
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct Global {
    pub(crate) sync: [u32; 2],
    pub(crate) access: [u32; 2],
}

/// What a group of an unknown type or an entry with a value outside the
/// title's mappings becomes: everything before, everything after.
pub(crate) const FULL: Global = Global { sync: [SYNC_ALL, SYNC_ALL], access: [ACCESS_COMMON, ACCESS_COMMON] };

impl Global {
    /// DirectX-Specs, Enhanced Barriers, "Single-Queue Simultaneous Access":
    /// buffers have no layout and concurrent reads need no ordering. But
    /// "Access Transitions" and "Sequential Barriers" permit a read pair
    /// to extend a previous write's visibility or execution dependency.
    /// An adjacent ALL/COMMON -> ALL/COMMON already covers both.
    fn buffer_reads(self) -> bool {
        self.known()
            && !self.sync.contains(&SYNC_NONE)
            && !self.sync.contains(&SYNC_SPLIT)
            && !self.orders_indirect()
            && self.access.iter().all(|&a| is_pure_read_access(a))
    }

    /// Whether what follows it reads indirect arguments behind it: SyncAfter
    /// covers execute-indirect and AccessAfter names indirect arguments or
    /// any access (the test vkd3d-proton makes,
    /// `d3d12_barrier_invalidates_indirect_arguments`).
    pub(crate) fn orders_indirect(&self) -> bool {
        self.sync[1] & (SYNC_ALL | SYNC_EXECUTE_INDIRECT) != 0
            && (self.access[1] == ACCESS_COMMON || self.access[1] & ACCESS_INDIRECT_ARGUMENT != 0)
    }

    /// Whether D3D12 takes its access pair in a global barrier. A global
    /// barrier changes no texture's layout, so it "may not be used in
    /// transitions that otherwise would require a layout change"
    /// (Microsoft's D3D12EnhancedBarriers.md, "Global Barriers"; the debug
    /// layer's id 1331, and the list does not close): the accesses a
    /// texture can be given, before and after together, must be ones a
    /// single layout allows ([`LAYOUTS`]; that this is the runtime's test
    /// is read from its two refusals, DEPTH_STENCIL_WRITE to
    /// SHADER_RESOURCE and the rule for COMMON, not from the
    /// specification). Any access before (COMMON) goes with any after
    /// alone, and NO_ACCESS is no global barrier's.
    fn global_takes(&self) -> bool {
        let [before, after] = self.access;
        if before == ACCESS_NO_ACCESS || after == ACCESS_NO_ACCESS {
            return false;
        }
        if before == ACCESS_COMMON {
            return after == ACCESS_COMMON;
        }
        let all_textures = LAYOUTS.iter().fold(0, |all, l| all | l);
        if after == ACCESS_COMMON {
            return (before & all_textures) & !LAYOUTS[0] == 0;
        }
        let textures = (before | after) & all_textures;
        LAYOUTS.iter().any(|layout| textures & !layout == 0)
    }

    /// Whether its values are in the image of the title's mappings.
    fn known(&self) -> bool {
        let access = |a: u32| a == ACCESS_NO_ACCESS || a & !ACCESS_IMAGE == 0;
        self.sync.iter().all(|&s| s & !SYNC_IMAGE == 0) && self.access.iter().all(|&a| access(a))
    }

    /// Whether `self` enforces every synchronization and cache-visibility edge
    /// that `other` enforces when both appear in the same `Barrier` call (after
    /// [`Read::normalize_globals`] has normalized access pairs).
    fn subsumes(self, other: Global) -> bool {
        let sync_covers = |a: u32, b: u32| (a & SYNC_ALL != 0) || (b & !a) == 0;
        let access_covers = |a: u32, b: u32| a == ACCESS_COMMON || (b != ACCESS_COMMON && (b & !a) == 0);
        sync_covers(self.sync[0], other.sync[0])
            && sync_covers(self.sync[1], other.sync[1])
            && access_covers(self.access[0], other.access[0])
            && access_covers(self.access[1], other.access[1])
    }

    #[cfg(feature = "diagnostics")]
    pub(crate) fn text(&self) -> String {
        format!(
            "sync {}>{} access {}>{}",
            sync_name(self.sync[0]),
            sync_name(self.sync[1]),
            access_name(self.access[0]),
            access_name(self.access[1])
        )
    }
}

#[cfg(feature = "diagnostics")]
const SYNC_NAMES: [(u32, &str); 19] = [
    (0x1, "ALL"),
    (0x2, "DRAW"),
    (0x4, "INDEX_INPUT"),
    (0x8, "VERTEX_SHADING"),
    (0x10, "PIXEL_SHADING"),
    (0x20, "DEPTH_STENCIL"),
    (0x40, "RENDER_TARGET"),
    (0x80, "COMPUTE_SHADING"),
    (0x100, "RAYTRACING"),
    (0x200, "COPY"),
    (0x400, "RESOLVE"),
    (0x800, "EXECUTE_INDIRECT"),
    (0x1000, "ALL_SHADING"),
    (0x2000, "NON_PIXEL_SHADING"),
    (0x4000, "EMIT_RTAS_POSTBUILD_INFO"),
    (0x8000, "CLEAR_UAV"),
    (0x80_0000, "BUILD_RTAS"),
    (0x100_0000, "COPY_RTAS"),
    (0x8000_0000, "SPLIT"),
];

#[cfg(feature = "diagnostics")]
const ACCESS_NAMES: [(u32, &str); 18] = [
    (0x1, "VERTEX_BUFFER"),
    (0x2, "CONSTANT_BUFFER"),
    (0x4, "INDEX_BUFFER"),
    (0x8, "RENDER_TARGET"),
    (0x10, "UNORDERED_ACCESS"),
    (0x20, "DEPTH_STENCIL_WRITE"),
    (0x40, "DEPTH_STENCIL_READ"),
    (0x80, "SHADER_RESOURCE"),
    (0x100, "STREAM_OUTPUT"),
    (0x200, "INDIRECT_ARGUMENT"),
    (0x400, "COPY_DEST"),
    (0x800, "COPY_SOURCE"),
    (0x1000, "RESOLVE_DEST"),
    (ACCESS_RESOLVE_SOURCE, "RESOLVE_SOURCE"),
    (0x4000, "RTAS_READ"),
    (0x8000, "RTAS_WRITE"),
    (0x1_0000, "SHADING_RATE_SOURCE"),
    (0x8000_0000, "NO_ACCESS"),
];

/// The names of the bits of `value`, joined by `|`; bits without a name in
/// hex; `zero` for none.
#[cfg(feature = "diagnostics")]
fn bit_names(value: u32, names: &[(u32, &str)], zero: &str) -> String {
    if value == 0 {
        return zero.to_owned();
    }
    let mut text = String::new();
    let mut left = value;
    for &(bit, name) in names {
        if value & bit != 0 {
            if !text.is_empty() {
                text.push('|');
            }
            text.push_str(name);
            left &= !bit;
        }
    }
    if left != 0 {
        if !text.is_empty() {
            text.push('|');
        }
        text.push_str(&format!("{left:#x}"));
    }
    text
}

#[cfg(feature = "diagnostics")]
fn sync_name(sync: u32) -> String {
    bit_names(sync, &SYNC_NAMES, "NONE")
}

#[cfg(feature = "diagnostics")]
fn access_name(access: u32) -> String {
    bit_names(access, &ACCESS_NAMES, "COMMON")
}

#[cfg(feature = "diagnostics")]
fn layout_name(layout: u32) -> String {
    if layout == u32::MAX { "UNDEFINED".to_owned() } else { layout.to_string() }
}

/// The number of distinct copies to scan before indexing a wide title call.
const TEXTURE_COPY_LINEAR_LIMIT: usize = 64;

/// What a title call states, read.
#[derive(Default)]
pub(crate) struct Read {
    // Resolve only after releasing the diagnostic maps' locks.
    candidates: Vec<(usize, BufferRecord)>,
    targets: crate::host::FastMap<usize, usize>,
    buffers: Vec<windows::Win32::Graphics::Direct3D12::D3D12_BUFFER_BARRIER>,
    /// Entries kept, as global barriers, in the title's order.
    pub(crate) kept: Vec<Global>,
    /// Entries dropped: SyncBefore NONE; SyncAfter NONE (SyncBefore not).
    pub(crate) dropped: [u32; 2],
    #[cfg(feature = "diagnostics")]
    rar: u32,
    #[cfg(feature = "diagnostics")]
    split_begins: u32,
    /// Whether a kept entry orders execute-indirect after it
    /// ([`Global::orders_indirect`]).
    pub(crate) orders_indirect: bool,
    /// Kept entries given the clamp's read ([`Read::normalize_globals`]).
    #[cfg(feature = "diagnostics")]
    widened: u32,
    /// Kept entries given any access ([`Read::normalize_globals`]).
    #[cfg(feature = "diagnostics")]
    any_access: u32,
    /// The call's texture entries as barriers on the host textures, in the
    /// title's order ([`Read::texture`]), and the host textures they
    /// borrow.
    textures: Vec<Texture>,
    /// Per-texture eligibility for same-layout RAR elision under `LARP_LAZY_BARRIERS=1`
    /// (parallel to `textures`, evaluated after `stated_batch` so layout tracking stays intact).
    tex_rar_eligible: Vec<bool>,
    /// Scratch index remap for [`elide_rar_textures`] (TLS-reused).
    tex_remap: Vec<usize>,
    repairs: Vec<(usize, Texture)>,
    copies: Vec<std::sync::Arc<crate::resource::HostTexture>>,
    // Only populated for a wide call. The keys are identities of Arcs in
    // copies, which owns them and determines their first-occurrence order.
    copy_indices: crate::host::FastMap<usize, usize>,
    /// Per texture barrier: its copy, whether the title may write it in
    /// the new layout (or the layer gives it zeros there), and whether a
    /// later list must start a new scope before naming it again
    /// ([`crate::host::HostList::stated_batch`]).
    says: Vec<(usize, bool, bool)>,
    /// The entries that take a depth texture with a colour twin into
    /// UNORDERED_ACCESS (true) or out of it: the texture's place in
    /// `copies`, its twin and the entry's subresource range. The twin is
    /// given what the depth texture holds behind the first kind, the depth
    /// texture what the twin holds ahead of the second (not where the
    /// other layout is UNDEFINED: nothing is held).
    twins: Vec<(bool, usize, std::sync::Arc<crate::resource::Twin>, [u32; 6])>,
    /// Texture entries whose texture has no host texture (the host refused
    /// it): not passed.
    refused: u32,
    /// The places in `textures` of the entries whose texture is
    /// [`Taken::Cleared`]: each is recorded first as a barrier to
    /// RENDER_TARGET, its subresources cleared to zero, then taken on to the
    /// layout the title named ([`title_groups`]).
    zeroed: Vec<usize>,
    /// As `zeroed`, of those that are [`Taken::Copied`]: recorded as the
    /// title states them, the zeros copied in behind ([`copied_batch`]).
    copied: Vec<usize>,
    /// The places in `textures` of the entries that take a texture of the
    /// alias pool's heap into use and wait for nothing: they are given a
    /// wait once the list has read them as stated ([`wait_for_the_memory`]).
    begun: Vec<usize>,
    /// The call is on a direct list, the only kind a target can be cleared
    /// on.
    direct: bool,
    compiler: bool,
    lazy: bool,
    /// Fallback split-begin table used when `Read` is exercised without a `LazyQueue`.
    local_splits: Vec<SplitBegin>,
    /// Diagnostics: what the call's texture entries that name a whole
    /// texture state of its layout, one entry a texture in the title's
    /// order: the resource and the layout its last entry goes to; and the
    /// textures of the entries that name a range ([`stated`]).
    #[cfg(feature = "diagnostics")]
    told: Vec<(usize, u32)>,
    #[cfg(feature = "diagnostics")]
    ranged_named: Vec<usize>,
}

/// The groups of a title call `(count, groups)`, read into `read` (emptied
/// first). A group of an unknown type or with a record count outside
/// 1..=1024, a call of more than 256 groups, and an entry with a value
/// outside the title's mappings, become [`FULL`] (counted).
#[cfg(test)]
fn read(count: u32, groups: *const u8, read: &mut Read, after_full: bool) {
    read_with_lazy(count, groups, read, after_full, None);
}

fn read_with_lazy(count: u32, groups: *const u8, read: &mut Read, after_full: bool, lazy: Option<&LazyQueue>) {
    read.candidates.clear();
    read.targets.clear();
    read.buffers.clear();
    read.kept.clear();
    read.dropped = [0; 2];
    read.orders_indirect = false;
    read.textures.clear();
    read.tex_rar_eligible.clear();
    read.tex_remap.clear();
    read.clear_copies();
    read.repairs.clear();
    read.says.clear();
    read.twins.clear();
    read.refused = 0;
    read.zeroed.clear();
    read.copied.clear();
    read.begun.clear();
    #[cfg(feature = "diagnostics")]
    {
        read.widened = 0;
        read.any_access = 0;
        read.told.clear();
        read.ranged_named.clear();
        read.rar = 0;
        read.split_begins = 0;
    }
    if groups.is_null() || count > MOST_GROUPS {
        #[cfg(feature = "diagnostics")]
        stats::add(stats::UNKNOWN_GROUPS, 1);
        read.keep(FULL);
    } else {
        // SAFETY: the title passes `count` groups.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        // A texture group can insert twin copies ahead of this batch.
        let covered = after_full && groups.iter().all(|group| group.kind == GROUP_BUFFER);
        #[cfg(feature = "diagnostics")]
        let track_layouts = crate::copystat::deep_checks();
        #[cfg(feature = "diagnostics")]
        let mut details = track_layouts.then(|| {
            // Lock order: pairs before objects.
            let pairs = stats::PAIRS.lock().unwrap_or_else(|e| e.into_inner());
            let objects = stats::OBJECTS.lock().unwrap_or_else(|e| e.into_inner());
            (pairs, objects)
        });
        #[cfg(feature = "diagnostics")]
        let mut details = details.as_mut().map(|(pairs, objects)| {
            (pairs.get_or_insert_with(Default::default), objects.get_or_insert_with(Default::default))
        });
        for group in groups {
            if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
                #[cfg(feature = "diagnostics")]
                stats::add(stats::UNKNOWN_GROUPS, 1);
                read.keep(FULL);
                continue;
            }
            match group.kind {
                GROUP_BUFFER => {
                    // SAFETY: the group holds `count` buffer barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::BUFFER_ENTRIES, u64::from(group.count));
                    for r in records {
                        let g = Global { sync: r.sync, access: r.access };
                        #[cfg(feature = "diagnostics")]
                        if let Some((pairs, objects)) = &mut details {
                            *pairs.entry(g).or_insert(0) += 1;
                            *objects.entry(r.resource).or_insert(0) += 1;
                        }
                        let before = read.kept.len();
                        read.take_buffer_for(r.resource, g, covered, lazy);
                        if read.kept.len() != before {
                            read.candidates.push((before, *r));
                        } else if let Some(wait) = memory_wait(g)
                            && alias_waits()
                            && shares_memory(r.resource)
                        {
                            read.keep(wait);
                        }
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: the group holds `count` texture barriers.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::TEXTURE_ENTRIES, u64::from(group.count));
                    for r in records {
                        #[cfg(feature = "diagnostics")]
                        if let Some((pairs, _)) = &mut details {
                            *pairs.entry(Global { sync: r.sync, access: r.access }).or_insert(0) += 1;
                            if r.sub[1] != 0 || r.sub[0] != ALL_SUBRESOURCES {
                                read.ranged_named.push(r.resource);
                            } else if let Some(t) = read.told.iter_mut().find(|t| t.0 == r.resource) {
                                t.1 = r.layout[1];
                            } else {
                                read.told.push((r.resource, r.layout[1]));
                            }
                        }
                        read.texture(r);
                    }
                }
                _ => {
                    #[cfg(feature = "diagnostics")]
                    stats::add(stats::UNKNOWN_GROUPS, 1);
                    read.keep(FULL);
                }
            }
        }
    }
    #[cfg(feature = "diagnostics")]
    {
        stats::add(stats::PASSED, (read.kept.len() - read.candidates.len()) as u64);
        stats::add(stats::DROPPED_BEFORE, u64::from(read.dropped[0]));
        stats::add(stats::DROPPED_AFTER, u64::from(read.dropped[1]));
        stats::add(stats::CALLS, 1);
        stats::add(stats::TEXTURES_PASSED, read.textures.len() as u64);
        stats::add(stats::TEXTURES_REFUSED, u64::from(read.refused));
        if read.orders_indirect {
            stats::add(stats::CALLS_ORDERING_INDIRECT, 1);
        }
    }
}

impl Read {
    /// The kept entries that order execute-indirect after them also order
    /// the clamp's read of the record, a compute shader's (`crate::indirect`)
    /// that stands between them and the fetch: SyncAfter EXECUTE_INDIRECT gets
    /// COMPUTE_SHADING, AccessAfter INDIRECT_ARGUMENT gets SHADER_RESOURCE.
    /// (vkd3d-proton's mapping of the two has both already; D3D12 does not
    /// promise it.)
    fn normalize_globals(&mut self) {
        self.normalize_globals_with(crate::indirect::may_read_arguments());
    }

    fn normalize_globals_with(&mut self, indirect_reads: bool) {
        for g in &mut self.kept {
            #[cfg(feature = "diagnostics")]
            let before = *g;
            normalize_indirect_reads_for(g, indirect_reads, self.lazy);
            #[cfg(feature = "diagnostics")]
            {
                self.widened += u32::from(*g != before);
            }
            // Widen first: the new SRV access participates in the host's
            // layout check. Unsupported pairs keep their sync ordering.
            if !g.global_takes() {
                g.access = [ACCESS_COMMON; 2];
                #[cfg(feature = "diagnostics")]
                {
                    self.any_access += 1;
                }
            }
        }
        #[cfg(feature = "diagnostics")]
        stats::add(stats::ANY_ACCESS, u64::from(self.any_access));
    }

    /// Removes duplicate and strictly subsumed global barriers within a single
    /// `Barrier` call in place.
    ///
    /// Title `GROUP_BUFFER` batches commonly carry many per-buffer barriers with
    /// identical `(sync, access)` masks, all of which map to global barriers on
    /// the host. Coalescing them after [`Self::normalize_globals`]
    /// sends only the minimal incomparable set to `ID3D12GraphicsCommandList7::Barrier`.
    fn coalesce_globals(&mut self) {
        coalesce_globals_vec(&mut self.kept);
    }

    #[inline]
    fn copy_index(&mut self, copy: &std::sync::Arc<crate::resource::HostTexture>) -> usize {
        let next = self.copies.len();
        if next >= TEXTURE_COPY_LINEAR_LIMIT {
            return self.indexed_copy(copy, next);
        }
        if let Some(at) = self.copies.iter().position(|held| std::sync::Arc::ptr_eq(held, copy)) {
            return at;
        }
        self.copies.push(copy.clone());
        next
    }

    #[inline(never)]
    fn indexed_copy(&mut self, copy: &std::sync::Arc<crate::resource::HostTexture>, next: usize) -> usize {
        use std::{collections::hash_map::Entry, sync::Arc};

        if self.copy_indices.is_empty() {
            self.copy_indices.extend(
                self.copies.iter().enumerate().map(|(at, held)| (Arc::as_ptr(held) as usize, at)),
            );
        }
        match self.copy_indices.entry(Arc::as_ptr(copy) as usize) {
            Entry::Occupied(at) => *at.get(),
            Entry::Vacant(at) => {
                at.insert(next);
                self.copies.push(copy.clone());
                next
            }
        }
    }

    fn clear_copies(&mut self) {
        use crate::host::Reuse;

        // A single call can contain many groups. Release oversized tables
        // and avoid clearing an already empty table on small calls.
        if !self.copy_indices.is_empty() {
            self.copy_indices.reuse();
        }
        self.copies.clear();
    }

    /// One texture entry of a group, as a barrier on the texture's host
    /// texture (made now if it is not: the module's notes), with what it
    /// says to the list and to the texture's twin.
    fn texture(&mut self, r: &TextureRecord) {
        use windows::core::Interface;
        let resource = r.resource as crate::object::This;
        let depth_unordered = !resource.is_null() && crate::resource::depth_and_unordered(resource);
        let [from, to] = r.layout;
        let need_twin = depth_unordered
            && ((to == LAYOUT_UNORDERED_ACCESS
                && !matches!(from, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED))
                || (from == LAYOUT_UNORDERED_ACCESS
                    && !matches!(to, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED)));
        let Some((copy, twin)) = (!resource.is_null())
            .then(|| {
                if need_twin {
                    crate::resource::host_side_with_twin(resource)
                } else {
                    crate::resource::host_side(resource)
                }
            })
            .flatten()
        else {
            self.refused += 1;
            return;
        };
        // A texture of the layer's own (an object at a loaded handle,
        // `crate::resource::HostTexture::rest`): its uses move it.
        if copy.rest().is_some() {
            return;
        }
        // An empty native cast list can mean a failed cast. Only title-filled
        // textures are excluded from TARGETS_AT, the source of placed alias copies.
        let widen = !self.compiler || crate::barrier_compiler::copy_reads(
            crate::resource::title_fills(resource),
            copy.casts(),
            crate::dlssfg::generated_each() != 0 || crate::slfg::live() || crate::hudless::wanted(),
        );
        let translate = |i: usize| side_with_copy(r.layout[i], r.access[i], r.sync[i], depth_unordered, widen);
        let before = translate(0);
        // Title resources each own their host copy; layer-owned textures returned
        // above. Distinct resources cannot alias a copy on this path.
        let at = self.copy_index(&copy);
        if depth_unordered {
            // The entry's texture barrier does not name the twin, so a global
            // one orders its accesses. The twin may not be made yet: a list
            // recorded later and run ahead of this one can make and write it.
            self.take(Global { sync: r.sync, access: r.access });
        }
        if let Some(twin) = twin {
            // The twin has its own transitions around the generated copy. A
            // global barrier cannot express a depth-to-colour layout change.
            if to == LAYOUT_UNORDERED_ACCESS && !matches!(from, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED) {
                self.twins.push((true, at, twin, r.sub));
            } else if from == LAYOUT_UNORDERED_ACCESS && !matches!(to, LAYOUT_UNORDERED_ACCESS | LAYOUT_UNDEFINED) {
                self.twins.push((false, at, twin, r.sub));
            }
        }
        let widen_none = !self.lazy || self.twins.iter().any(|t| t.0);
        let (after, terminal) = finish_side_with(translate(1), widen_none);
        let mut zeros = false;
        // (Only an entry out of the undefined layout takes a texture into
        // use: the others cost no query of the resource.)
        if self.direct && r.layout[0] == LAYOUT_UNDEFINED && r.layout[1] != LAYOUT_UNDEFINED && copy.pooled() {
            // SAFETY: a plain query on a live resource.
            let desc = unsafe { copy.texture.GetDesc() };
            if let Some(taken) = taken(r.layout, r.flags, desc.Flags, desc.Format.0 as u32, desc.SampleDesc.Count) {
                note_taken(taken);
                if !matches!(taken, Taken::Cleared | Taken::Copied) {
                    note_left(|| Left {
                        size: [desc.Width as u32, desc.Height, u32::from(desc.DepthOrArraySize)],
                        mips: u32::from(desc.MipLevels),
                        samples: desc.SampleDesc.Count,
                        format: desc.Format.0 as u32,
                        made: desc.Flags.0 as u32,
                        taken,
                        layout: r.layout[1],
                        sync: r.sync[1],
                    });
                }
                let list = match taken {
                    Taken::Cleared => Some(&mut self.zeroed),
                    Taken::Copied => Some(&mut self.copied),
                    _ => None,
                };
                zeros = list.is_some();
                list.into_iter().for_each(|list| list.push(self.textures.len()));
            }
        }
        if before.0 == LAYOUT_UNDEFINED
            && after.0 != LAYOUT_UNDEFINED
            && before.2 == SYNC_NONE
            && copy.pooled()
            && alias_waits()
        {
            self.begun.push(self.textures.len());
        }
        let rar_ok = self.lazy
            && !depth_unordered
            && !zeros
            && r.flags == 0
            && before.0 == after.0
            && before.0 != LAYOUT_UNDEFINED
            && !terminal
            && !r.sync.contains(&SYNC_NONE)
            && !r.sync.contains(&SYNC_SPLIT)
            && !matches!(before.2, SYNC_NONE | SYNC_SPLIT)
            && !matches!(after.2, SYNC_NONE | SYNC_SPLIT)
            && is_pure_read_access(r.access[0])
            && is_pure_read_access(r.access[1])
            && is_pure_read_access(before.1)
            && is_pure_read_access(after.1);
        self.textures.push(Texture {
            sync: [before.2, after.2],
            access: [before.1, after.1],
            layout: [before.0, after.0],
            resource: copy.texture.as_raw(),
            sub: r.sub,
            flags: r.flags,
        });
        self.tex_rar_eligible.push(rar_ok);
        self.says.push((at, zeros || written_layout(r.layout[1]), terminal));
    }

    fn keep(&mut self, g: Global) {
        self.orders_indirect |= g.orders_indirect();
        self.kept.push(g);
    }

    /// Enhanced Barriers, "Split Barriers": a begin and its end must
    /// match. At record time we cannot rule out an end in this execution
    /// scope. A global cannot carry SYNC_SPLIT (no resource for the driver
    /// to track). Both halves are outside SYNC_IMAGE and go through
    /// `take`'s FULL fallback, even for read pairs.
    #[cfg(test)]
    fn take_buffer(&mut self, g: Global, covered: bool) {
        self.take_buffer_for(0, g, covered, None);
    }

    fn take_buffer_for(&mut self, resource: usize, g: Global, covered: bool, lazy: Option<&LazyQueue>) {
        if covered && g.buffer_reads() {
            #[cfg(feature = "diagnostics")]
            {
                self.rar += 1;
            }
            return;
        }
        #[cfg(feature = "diagnostics")]
        if g.sync[1] == windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT.0 as u32 {
            self.split_begins += 1;
        }
        self.take_for(resource, g, lazy);
    }

    /// One entry of a group: kept, dropped, or made [`FULL`].
    fn take(&mut self, g: Global) {
        self.take_for(0, g, None);
    }

    fn take_for(&mut self, resource: usize, mut g: Global, lazy: Option<&LazyQueue>) {
        let mut is_split_end = false;
        if self.lazy {
            if g.sync[1] == SYNC_SPLIT && g.sync[0] != SYNC_SPLIT {
                if let Some(lazy) = lazy {
                    lazy.record_split_begin(resource, g.sync[0], g.access[0]);
                } else {
                    record_split_begin(&mut self.local_splits, resource, g.sync[0], g.access[0]);
                }
                return;
            }
            if g.sync[0] == SYNC_SPLIT && g.sync[1] != SYNC_SPLIT {
                is_split_end = true;
                let saved = if let Some(lazy) = lazy {
                    lazy.take_split_begin(resource)
                } else {
                    take_split_begin(&mut self.local_splits, resource)
                };
                if let Some((sync_before, access_before)) = saved {
                    g.sync[0] = sync_before;
                    g.access[0] = access_before;
                } else {
                    g.sync[0] = SYNC_ALL;
                    if g.access[0] == ACCESS_NO_ACCESS {
                        g.access[0] = ACCESS_COMMON;
                    }
                }
                for sync in &mut g.sync {
                    if *sync & SYNC_ALL != 0 {
                        *sync = SYNC_ALL;
                    }
                }
            }
        }
        if !g.known() {
            #[cfg(feature = "diagnostics")]
            stats::add(stats::UNKNOWN_VALUES, 1);
            self.keep(FULL);
        } else if g.sync[0] == SYNC_NONE {
            self.dropped[0] += 1;
        } else if g.sync[1] == SYNC_NONE {
            self.dropped[1] += 1;
        } else if is_split_end && !buffer_access(g) {
            self.keep(FULL);
        } else {
            self.keep(g);
        }
    }
}

/// The ops line of a title call `(count, groups)` that [`read`] read into
/// `read`: each entry in the title's order, then what was kept, and what the
/// host was given (`recorded`).
#[cfg(feature = "diagnostics")]
pub(crate) fn describe(count: u32, groups: *const u8, read: &Read, recorded: &str) -> String {
    let mut text = String::from("title barriers:");
    if groups.is_null() || count > MOST_GROUPS {
        text.push_str(&format!(" {count} groups at {groups:?}: not read"));
    } else {
        // SAFETY: as in `read`.
        let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        let mut first = true;
        for group in groups {
            let mut entry = |s: String| {
                text.push_str(if first { " " } else { "; " });
                text.push_str(&s);
                first = false;
            };
            match group.kind {
                _ if group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS => {
                    entry(format!("group of type {} with {} records: not read", group.kind, group.count))
                }
                GROUP_BUFFER => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<BufferRecord>(), group.count as usize)
                    };
                    for r in records {
                        let range = if (r.offset, r.size) == (0, u64::MAX) {
                            String::new()
                        } else {
                            format!(" range {:#x}+{:#x}", r.offset, r.size)
                        };
                        entry(format!(
                            "buffer {:#x}{range} {}",
                            r.resource,
                            Global { sync: r.sync, access: r.access }.text()
                        ));
                    }
                }
                GROUP_TEXTURE => {
                    // SAFETY: as in `read`.
                    let records = unsafe {
                        std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize)
                    };
                    for r in records {
                        let s = r.sub;
                        entry(format!(
                            "texture {:#x} sub {}+{} {}+{} plane {}+{} {} layout {}>{} flags {:#x}",
                            r.resource,
                            s[0],
                            s[1],
                            s[2],
                            s[3],
                            s[4],
                            s[5],
                            Global { sync: r.sync, access: r.access }.text(),
                            layout_name(r.layout[0]),
                            layout_name(r.layout[1]),
                            r.flags
                        ));
                    }
                }
                kind => entry(format!("group of unknown type {kind} with {} records", group.count)),
            }
        }
    }
    let widened = if read.widened > 0 {
        format!(" ({} given COMPUTE_SHADING / SHADER_RESOURCE for the clamp's read)", read.widened)
    } else {
        String::new()
    };
    let widened = if read.any_access > 0 {
        format!("{widened} ({} given any access: pairs no global barrier takes)", read.any_access)
    } else {
        widened
    };
    text.push_str(&format!(
        " -> {} global{widened}, {} dropped (SyncBefore NONE {}, SyncAfter NONE {}, covered reads {}){}; {recorded}",
        read.kept.len(),
        read.dropped[0] + read.dropped[1] + read.rar,
        read.dropped[0],
        read.dropped[1],
        read.rar,
        if read.orders_indirect { ", orders execute-indirect" } else { "" },
    ));
    text
}

const RT_STAGES: u32 = SYNC_BUILD_RTAS | SYNC_COPY_RTAS | SYNC_COMPUTE_SHADING;
const RT_WRITES: u32 = ACCESS_RTAS_WRITE | ACCESS_UNORDERED_ACCESS;

/// Bound the linear hazard scans between RT barriers to 1 KiB of address pairs.
pub(crate) const MAX_RT_RANGES: usize = 64;

fn rt_post_global(is_compute_list: bool) -> Global {
    let shading = if is_compute_list { SYNC_COMPUTE_SHADING } else { SYNC_ALL_SHADING };
    Global {
        sync: [RT_STAGES, shading | SYNC_BUILD_RTAS | SYNC_COPY_RTAS | SYNC_COPY],
        // BUILD_RTAS and COPY_RTAS both require RTAS_WRITE on their side of the barrier.
        access: [RT_WRITES, RT_WRITES | ACCESS_RTAS_READ | ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE],
    }
}

// One recording thread owns the command stream. With batching enabled, the
// relaxed flag avoids taking the mutex on empty draws, dispatches and copies.
// The default-off path returns before reading it. The mutex protects storage,
// never a D3D12 call.
#[derive(Default)]
pub(crate) struct Pending {
    pub(crate) compiler: bool,
    pub(crate) compute_copy: bool,
    enabled: bool,
    active: std::sync::atomic::AtomicBool,
    batch: std::sync::Mutex<RtBatch>,
    work: Option<Box<Work>>,
    /// [`crate::shadow::grids_mark`] when this recording began ([`grid_made_since`]).
    grids_at: std::sync::atomic::AtomicU64,
    lazy: Option<Box<LazyQueue>>,
}

const CONSUMER_SHADING: usize = 0;
const CONSUMER_INDIRECT: usize = 1;
const CONSUMER_COPY: usize = 2;
const CONSUMER_OTHER: usize = 3;
const CONSUMER_COUNT: usize = 4;

const SHADING_SYNC_BITS: u32 =
    DIRTY_VERTEX_SHADING | DIRTY_PIXEL_SHADING | SYNC_COMPUTE_SHADING | SYNC_ALL_SHADING | SYNC_NON_PIXEL_SHADING;
const SHADING_ALL_STAGE_BITS: u32 =
    DIRTY_VERTEX_SHADING | DIRTY_PIXEL_SHADING | SYNC_COMPUTE_SHADING | DIRTY_RAYTRACING;
const COPY_SYNC_BITS: u32 = SYNC_COPY;

const MAX_SPLIT_BEGINS: usize = 64;
const MAX_DRAINED_BUFFERS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SplitBegin {
    /// Title resource address (`0` for unkeyed/global).
    resource: usize,
    sync_before: u32,
    access_before: u32,
}

fn record_split_begin(table: &mut Vec<SplitBegin>, resource: usize, mut sync_before: u32, access_before: u32) {
    // Only record well-formed non-NONE begin scopes; malformed ones fall back to FULL on end.
    if sync_before == SYNC_NONE
        || sync_before & !SYNC_IMAGE != 0
        || (access_before != ACCESS_NO_ACCESS && access_before & !ACCESS_IMAGE != 0)
    {
        return;
    }
    if sync_before & SYNC_ALL != 0 {
        sync_before = SYNC_ALL;
    }
    if resource != 0
        && let Some(entry) = table.iter_mut().rev().find(|e| e.resource == resource)
    {
        entry.sync_before = sync_before;
        entry.access_before = access_before;
        return;
    }
    if table.len() >= MAX_SPLIT_BEGINS {
        table.remove(0);
    }
    table.push(SplitBegin { resource, sync_before, access_before });
}

fn take_split_begin(table: &mut Vec<SplitBegin>, resource: usize) -> Option<(u32, u32)> {
    let pos = table.iter().rposition(|e| e.resource == resource)?;
    let entry = table.remove(pos);
    Some((entry.sync_before, entry.access_before))
}

struct LazyQueue {
    non_empty: std::sync::atomic::AtomicBool,
    /// Per-consumer dirty producer-stage matrix:
    /// `[0=SHADING, 1=INDIRECT, 2=COPY, 3=OTHER/ALL]`.
    /// Each slot starts at `DIRTY_ALL` so a list's first barrier can still
    /// order against an earlier list in the same `ExecuteCommandLists` submission.
    dirty_stages: [std::sync::atomic::AtomicU32; CONSUMER_COUNT],
    /// Per consumer class, the stages a recorded barrier handed work to that
    /// the class does not all see: the stages after a title barrier or a
    /// global wait of the layer's, where it did not carry the work to the
    /// whole class ([`note_received`]). A
    /// later barrier from one of them may be the title's way of passing that
    /// work on (`A -> B`, then `B -> C`), so it is not clean although the
    /// stage itself did nothing ([`is_clean_for_consumers`]). A stage leaves
    /// when a global barrier carries what it holds to the whole class, as it
    /// leaves `dirty_stages`. Starts empty: a stage is clean only behind such
    /// a barrier of this list, which carried on whatever an earlier list of
    /// the submission had handed it.
    received: [std::sync::atomic::AtomicU32; CONSUMER_COUNT],
    /// Producer stages marked dirty since the last `emit_lazy` flush, used to
    /// invalidate per-buffer drained state without taking a lock in `mark_dirty`.
    dirty_since_flush: std::sync::atomic::AtomicU32,
    /// UAV-writing stages that may have executed since the last global barrier
    /// making UAV writes visible to `SYNC_COPY` (`ACCESS_COPY_SOURCE`). Starts
    /// at `DIRTY_UAV` so a list's first card-constants copy still orders
    /// against an earlier list in the same `ExecuteCommandLists` submission.
    uav_copy_dirty: std::sync::atomic::AtomicU32,
    queue: std::sync::Mutex<LazyBatch>,
    /// Per-buffer drained matrix for narrowed `D3D12_BUFFER_BARRIER`s, kept across
    /// `emit_lazy` flushes and invalidated per producer stage on `mark_dirty`.
    buffer_drained: std::sync::Mutex<Vec<(usize, [u32; CONSUMER_COUNT])>>,
    /// Saved `SYNC_SPLIT` begin halves on this list, kept across `emit_lazy`
    /// flushes and cleared only on `LazyQueue::clear()`.
    split_begins: std::sync::Mutex<Vec<SplitBegin>>,
}

#[derive(Default)]
struct LazyBatch {
    globals: Vec<Global>,
    buffers: Vec<BufferBarrier>,
    textures: Vec<Texture>,
    /// True when `buffers` contains at least one non-`card_constants` title
    /// buffer barrier (which must call `HostList::noted_barrier` rather than
    /// `noted_card_constants_barrier` to invalidate promoted CBV caches).
    has_title_buffer: bool,
}

// SAFETY: `Texture::resource` and `BufferBarrier::pResource` borrow COM
// pointers whose owning `HostTexture` / `ID3D12Resource` references are
// retained by the owning `HostList` until `HostList::clear()`, which clears
// `pending_barriers` before dropping held resources.
unsafe impl Send for LazyBatch {}

impl LazyQueue {
    fn new() -> Self {
        Self {
            non_empty: std::sync::atomic::AtomicBool::new(false),
            dirty_stages: [const { std::sync::atomic::AtomicU32::new(DIRTY_ALL) }; CONSUMER_COUNT],
            received: [const { std::sync::atomic::AtomicU32::new(0) }; CONSUMER_COUNT],
            dirty_since_flush: std::sync::atomic::AtomicU32::new(0),
            uav_copy_dirty: std::sync::atomic::AtomicU32::new(DIRTY_UAV),
            queue: std::sync::Mutex::new(LazyBatch::default()),
            buffer_drained: std::sync::Mutex::new(Vec::new()),
            split_begins: std::sync::Mutex::new(Vec::new()),
        }
    }

    fn clear(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        self.non_empty.store(false, Relaxed);
        for slot in &self.dirty_stages {
            slot.store(DIRTY_ALL, Relaxed);
        }
        for slot in &self.received {
            slot.store(0, Relaxed);
        }
        self.dirty_since_flush.store(0, Relaxed);
        self.uav_copy_dirty.store(DIRTY_UAV, Relaxed);
        let mut batch = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        batch.globals.clear();
        batch.buffers.clear();
        batch.textures.clear();
        batch.has_title_buffer = false;
        drop(batch);
        self.buffer_drained.lock().unwrap_or_else(|e| e.into_inner()).clear();
        self.split_begins.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn load_dirty(&self) -> [u32; CONSUMER_COUNT] {
        use std::sync::atomic::Ordering::Relaxed;
        std::array::from_fn(|i| self.dirty_stages[i].load(Relaxed))
    }

    fn load_received(&self) -> [u32; CONSUMER_COUNT] {
        use std::sync::atomic::Ordering::Relaxed;
        std::array::from_fn(|i| self.received[i].load(Relaxed))
    }

    /// A barrier from `sync_before` to `(sync_after, access_after)` was
    /// recorded ([`note_received`]).
    fn note_received(&self, sync_before: u32, sync_after: u32, access_after: u32) {
        use std::sync::atomic::Ordering::Relaxed;
        let mut added = [0; CONSUMER_COUNT];
        note_received(&mut added, sync_before, sync_after, access_after);
        for (slot, bits) in self.received.iter().zip(added) {
            if bits != 0 {
                slot.fetch_or(bits, Relaxed);
            }
        }
    }

    fn mark_dirty_stages(&self, stages: u32) {
        use std::sync::atomic::Ordering::Relaxed;
        for slot in &self.dirty_stages {
            slot.fetch_or(stages, Relaxed);
        }
        self.dirty_since_flush.fetch_or(stages, Relaxed);
        let uav = stages & DIRTY_UAV;
        if uav != 0 {
            self.uav_copy_dirty.fetch_or(uav, Relaxed);
        }
    }

    fn clear_all_dirty(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        for slot in self.dirty_stages.iter().chain(&self.received) {
            slot.store(0, Relaxed);
        }
        self.dirty_since_flush.store(0, Relaxed);
        self.uav_copy_dirty.store(0, Relaxed);
        self.buffer_drained.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn clear_drained_global(&self, g: Global) {
        use std::sync::atomic::Ordering::Relaxed;
        // First what it hands on, then what it settles: in a class it carries
        // its work to whole, the stages it drains hold nothing the class lacks.
        self.note_received(g.sync[0], g.sync[1], g.access[1]);
        let drained = drained_producer_stages(g.sync[0], g.access[0]);
        if drained != 0 {
            let consumers = covered_consumer_mask(g.sync[1], g.access[1]);
            if consumers != 0 {
                for (i, slot) in self.dirty_stages.iter().enumerate() {
                    if consumers & (1 << i) != 0 {
                        slot.fetch_and(!drained, Relaxed);
                        self.received[i].fetch_and(!drained, Relaxed);
                    }
                }
            }
        }
        let drained_uav = drained_uav_for_copy(g);
        if drained_uav != 0 {
            self.uav_copy_dirty.fetch_and(!drained_uav, Relaxed);
        }
    }

    fn record_split_begin(&self, resource: usize, sync_before: u32, access_before: u32) {
        let mut splits = self.split_begins.lock().unwrap_or_else(|e| e.into_inner());
        record_split_begin(&mut splits, resource, sync_before, access_before);
    }

    fn take_split_begin(&self, resource: usize) -> Option<(u32, u32)> {
        let mut splits = self.split_begins.lock().unwrap_or_else(|e| e.into_inner());
        take_split_begin(&mut splits, resource)
    }
}

/// The sync bits that stand for several stages.
const SYNC_AGGREGATES: u32 = SYNC_DRAW | SYNC_ALL_SHADING | SYNC_NON_PIXEL_SHADING;

/// The stages `sync` may stand for, for the question whether one of them is
/// dirty: every stage for a bit no work marks (a video stage, a split, one of
/// a later D3D12), so that a barrier naming it is never taken for clean.
fn expand_sync_before(sync_before: u32) -> u32 {
    if sync_before & !(SYNC_ALL | SYNC_AGGREGATES | DIRTY_ALL) != 0 {
        return DIRTY_ALL;
    }
    named_stages(sync_before)
}

/// The stages `sync` names, for what a recorded barrier settles: nothing for
/// a bit no work marks.
fn named_stages(sync_before: u32) -> u32 {
    if sync_before & SYNC_ALL != 0 {
        return DIRTY_ALL;
    }
    let mut stages = sync_before & DIRTY_ALL;
    if sync_before & SYNC_DRAW != 0 {
        stages |= DIRTY_DRAW;
    }
    if sync_before & SYNC_ALL_SHADING != 0 {
        stages |= DIRTY_VERTEX_SHADING | DIRTY_PIXEL_SHADING | DIRTY_COMPUTE_SHADING | DIRTY_RAYTRACING;
    }
    if sync_before & SYNC_NON_PIXEL_SHADING != 0 {
        stages |= DIRTY_VERTEX_SHADING | DIRTY_COMPUTE_SHADING | DIRTY_RAYTRACING;
    }
    stages
}

/// Producer stages whose writes are made available by `(sync_before, access_before)`.
fn drained_producer_stages(sync_before: u32, access_before: u32) -> u32 {
    if access_before == ACCESS_NO_ACCESS {
        return 0;
    }
    let stages = named_stages(sync_before);
    if access_before == ACCESS_COMMON {
        return stages;
    }
    let mut cleared = 0u32;
    if stages & DIRTY_COMPUTE_SHADING != 0 && access_before & ACCESS_UNORDERED_ACCESS != 0 {
        cleared |= DIRTY_COMPUTE_SHADING;
    }
    if stages & DIRTY_PIXEL_SHADING != 0 && access_before & ACCESS_UNORDERED_ACCESS != 0 {
        cleared |= DIRTY_PIXEL_SHADING;
    }
    if stages & DIRTY_VERTEX_SHADING != 0 && access_before & ACCESS_UNORDERED_ACCESS != 0 {
        cleared |= DIRTY_VERTEX_SHADING;
    }
    if stages & DIRTY_RAYTRACING != 0 && access_before & ACCESS_UNORDERED_ACCESS != 0 {
        cleared |= DIRTY_RAYTRACING;
    }
    if stages & DIRTY_CLEAR_UAV != 0 && access_before & ACCESS_UNORDERED_ACCESS != 0 {
        cleared |= DIRTY_CLEAR_UAV;
    }
    if stages & DIRTY_RENDER_TARGET != 0 && access_before & ACCESS_RENDER_TARGET != 0 {
        cleared |= DIRTY_RENDER_TARGET;
    }
    if stages & DIRTY_DEPTH_STENCIL != 0 && access_before & ACCESS_DEPTH_STENCIL_WRITE != 0 {
        cleared |= DIRTY_DEPTH_STENCIL;
    }
    if stages & DIRTY_COPY != 0 && access_before & ACCESS_COPY_DEST != 0 {
        cleared |= DIRTY_COPY;
    }
    if stages & DIRTY_RESOLVE != 0 && access_before & ACCESS_RESOLVE_DEST != 0 {
        cleared |= DIRTY_RESOLVE;
    }
    if stages & DIRTY_BUILD_RTAS != 0 && access_before & ACCESS_RTAS_WRITE != 0 {
        cleared |= DIRTY_BUILD_RTAS;
    }
    if stages & DIRTY_COPY_RTAS != 0 && access_before & ACCESS_RTAS_WRITE != 0 {
        cleared |= DIRTY_COPY_RTAS;
    }
    cleared
}

/// Consumer classes made visible by `(sync_after, access_after)`.
fn covered_consumer_mask(sync_after: u32, access_after: u32) -> u8 {
    const ALL_SHADING_ACCESSES: u32 = 0x1 // ACCESS_VERTEX_BUFFER
        | ACCESS_STREAM_OUTPUT
        | ACCESS_SHADER_RESOURCE
        | ACCESS_CONSTANT_BUFFER
        | ACCESS_UNORDERED_ACCESS;
    const ALL_COPY_ACCESSES: u32 = ACCESS_COPY_SOURCE | ACCESS_COPY_DEST;
    if access_after == ACCESS_NO_ACCESS || sync_after == SYNC_NONE {
        return 0;
    }
    let all_access = access_after == ACCESS_COMMON;
    let mut mask = 0u8;
    let covers_shading_sync = sync_after & (SYNC_ALL | SYNC_ALL_SHADING) != 0
        || (sync_after & SHADING_ALL_STAGE_BITS) == SHADING_ALL_STAGE_BITS;
    if covers_shading_sync
        && (all_access || (access_after & ALL_SHADING_ACCESSES) == ALL_SHADING_ACCESSES)
    {
        mask |= 1 << CONSUMER_SHADING;
    }
    if sync_after & (SYNC_ALL | SYNC_EXECUTE_INDIRECT) != 0
        && (all_access || access_after & ACCESS_INDIRECT_ARGUMENT != 0)
    {
        mask |= 1 << CONSUMER_INDIRECT;
    }
    if sync_after & (SYNC_ALL | SYNC_COPY) != 0
        && (all_access || (access_after & ALL_COPY_ACCESSES) == ALL_COPY_ACCESSES)
    {
        mask |= 1 << CONSUMER_COPY;
    }
    if sync_after & SYNC_ALL != 0 && all_access {
        mask |= 1 << CONSUMER_OTHER;
    }
    mask
}

/// Consumer classes targeted by `sync_after` (conservative superset for elision).
fn target_consumer_mask(sync_after: u32) -> u8 {
    if sync_after == SYNC_NONE {
        return 0;
    }
    if sync_after & SYNC_ALL != 0 {
        return 0b1111;
    }
    let mut mask = 0u8;
    if sync_after & SHADING_SYNC_BITS != 0 {
        mask |= 1 << CONSUMER_SHADING;
    }
    if sync_after & SYNC_EXECUTE_INDIRECT != 0 {
        mask |= 1 << CONSUMER_INDIRECT;
    }
    if sync_after & COPY_SYNC_BITS != 0 {
        mask |= 1 << CONSUMER_COPY;
    }
    let known_non_other = SHADING_SYNC_BITS | SYNC_EXECUTE_INDIRECT | COPY_SYNC_BITS;
    if sync_after & !known_non_other != 0 {
        mask |= 1 << CONSUMER_OTHER;
    }
    mask
}

/// Whether a barrier from `sync_before` to `sync_after` would give the stages
/// after it nothing they lack: none of the stages before it ran since a
/// barrier carried its work to every consumer of the classes after
/// (`dirty`), and none was handed work those classes do not all see
/// (`received`, [`LazyQueue::received`]). A barrier that names no stage
/// before it (`SYNC_NONE`) is an access boundary and never clean.
fn is_clean_for_consumers(
    sync_before: u32,
    sync_after: u32,
    dirty: [u32; CONSUMER_COUNT],
    received: [u32; CONSUMER_COUNT],
) -> bool {
    let mask = target_consumer_mask(sync_after);
    if mask == 0 || sync_before == SYNC_NONE {
        return false;
    }
    let producers = expand_sync_before(sync_before);
    let mut target_dirty = 0u32;
    for slot in 0..CONSUMER_COUNT {
        if mask & (1 << slot) != 0 {
            target_dirty |= dirty[slot] | received[slot];
        }
    }
    target_dirty & producers == 0
}

/// What recording a barrier from `sync_before` to `(sync_after, access_after)`
/// adds to `received`: in each class it does not carry its work to whole
/// ([`covered_consumer_mask`]), the stages after it now hold what the stages
/// before it did or saw, and the rest of the class may not. A stage that is
/// the barrier's only stage before is handed nothing: what it did or saw it
/// held already, so a title's repeat of such a barrier stays clean.
fn note_received(received: &mut [u32; CONSUMER_COUNT], sync_before: u32, sync_after: u32, access_after: u32) {
    let covered = covered_consumer_mask(sync_after, access_after);
    let mut holders = expand_sync_before(sync_after);
    let before = expand_sync_before(sync_before);
    if before.is_power_of_two() {
        holders &= !before;
    }
    for (slot, bits) in received.iter_mut().enumerate() {
        if covered & (1 << slot) == 0 {
            *bits |= holders;
        }
    }
}

/// The access a texture barrier counts with in [`note_received`]: by its
/// stages after alone. A global barrier may pass a texture on to other
/// stages, but another kind of access to it takes a texture barrier of its
/// own, and those are never dropped.
const TEXTURE_HANDS_ON: u32 = ACCESS_COMMON;

/// `DIRTY_UAV` stages made visible to `SYNC_COPY` (`ACCESS_COPY_SOURCE`) by
/// global barrier `g`.
fn drained_uav_for_copy(g: Global) -> u32 {
    if g.sync[1] & (SYNC_ALL | SYNC_COPY) == 0 {
        return 0;
    }
    if g.access[1] != ACCESS_COMMON && g.access[1] & ACCESS_COPY_SOURCE == 0 {
        return 0;
    }
    if g.access[0] != ACCESS_COMMON && g.access[0] & ACCESS_UNORDERED_ACCESS == 0 {
        return 0;
    }
    named_stages(g.sync[0]) & DIRTY_UAV
}

fn coalesce_globals_vec(kept: &mut Vec<Global>) {
    if kept.len() <= 1 {
        return;
    }
    if kept.contains(&FULL) {
        kept.clear();
        kept.push(FULL);
        return;
    }
    let mut write = 0usize;
    for read in 0..kept.len() {
        let g = kept[read];
        if kept[..write].iter().any(|prev| prev.subsumes(g)) {
            continue;
        }
        let mut keep = 0usize;
        for i in 0..write {
            if !g.subsumes(kept[i]) {
                kept[keep] = kept[i];
                keep += 1;
            }
        }
        kept[keep] = g;
        write = keep + 1;
    }
    kept.truncate(write);
}

/// Drops the queued barriers that would give the stages after them nothing
/// ([`is_clean_for_consumers`]). The queue holds several title calls with no
/// order among its entries, and one that stays hands work on
/// ([`note_received`]) that another may be there to pass further (`A -> B`,
/// then `B -> C`): so the entries are gone through until none more stays.
/// `textures`, the queued texture barriers, all stay and hand work on alike.
fn elide_clean_barriers(
    globals: &mut Vec<Global>,
    buffers: &mut Vec<BufferBarrier>,
    textures: &[Texture],
    dirty: [u32; CONSUMER_COUNT],
    mut received: [u32; CONSUMER_COUNT],
    buffer_drained: &[(usize, [u32; CONSUMER_COUNT])],
) {
    let boundary = |g: &Global| g.access[0] == ACCESS_NO_ACCESS || g.access[1] == ACCESS_NO_ACCESS;
    let of = |b: &BufferBarrier| Global {
        sync: [b.SyncBefore.0 as u32, b.SyncAfter.0 as u32],
        access: [b.AccessBefore.0 as u32, b.AccessAfter.0 as u32],
    };
    for t in textures {
        note_received(&mut received, t.sync[0], t.sync[1], TEXTURE_HANDS_ON);
    }
    let mut stays = smallvec::SmallVec::<[bool; 64]>::from_elem(false, globals.len() + buffers.len());
    loop {
        let mut more = false;
        for (at, g) in globals.iter().enumerate() {
            if !stays[at] && (boundary(g) || !is_clean_for_consumers(g.sync[0], g.sync[1], dirty, received)) {
                stays[at] = true;
                note_received(&mut received, g.sync[0], g.sync[1], g.access[1]);
                more = true;
            }
        }
        for (at, b) in buffers.iter().enumerate() {
            let at = globals.len() + at;
            if stays[at] {
                continue;
            }
            let g = of(b);
            let raw = b.pResource.as_ref().map_or(0, |r| r.as_raw() as usize);
            let effective = if let Some((_, drained)) = buffer_drained.iter().find(|&&(r, _)| r == raw) {
                std::array::from_fn(|i| dirty[i] & !drained[i])
            } else {
                dirty
            };
            if boundary(&g) || !is_clean_for_consumers(g.sync[0], g.sync[1], effective, received) {
                stays[at] = true;
                note_received(&mut received, g.sync[0], g.sync[1], g.access[1]);
                more = true;
            }
        }
        if !more {
            break;
        }
    }
    let mut at = 0;
    globals.retain(|_| {
        at += 1;
        stays[at - 1]
    });
    buffers.retain(|_| {
        at += 1;
        stays[at - 1]
    });
}

// One recording thread, as for RT above. The relaxed flags only skip empty
// drains. Never hold a storage lock across a driver call.
#[derive(Default)]
struct Work {
    copying: std::sync::atomic::AtomicBool,
    copies: std::sync::Mutex<Vec<CopySide>>,
}

/// A live resource of known independent storage. A texture or committed
/// readback block is tracked whole. Buffers also carry both address ranges.
#[derive(Clone)]
pub(crate) struct CopySide {
    // Runs store source/destination pairs in recording order.
    target: Option<ID3D12Resource>,
    aliases: smallvec::SmallVec<[ID3D12Resource; 4]>,
    texture: Option<(u32, u32)>,
    #[cfg(feature = "diagnostics")]
    site: CopySite,
    resource: usize,
    ranges: Option<[(u64, u64); 2]>,
}

impl CopySide {
    /// The caller has ruled out aliased placements.
    pub(crate) fn whole(resource: usize) -> Self {
        Self { target: None, aliases: smallvec::SmallVec::new(), texture: None, resource, ranges: None,
            #[cfg(feature = "diagnostics")]
            site: CopySite::Owned,
        }
    }

    /// Reject null, empty and wrapping spans rather than guessing disjointness.
    pub(crate) fn buffer(resource: usize, title: u64, gpu: u64, len: u64) -> Option<Self> {
        if resource == 0 || title == 0 || gpu == 0 || len == 0 {
            return None;
        }
        let ranges = [(title, title.checked_add(len)?), (gpu, gpu.checked_add(len)?)];
        Some(Self { ranges: Some(ranges), ..Self::whole(resource) })
    }

    pub(crate) fn meets(&self, other: &Self) -> bool {
        self.resource == other.resource || self.ranges.zip(other.ranges).is_some_and(|(a, b)| {
            crate::rt::ranges_overlap(a[0], b[0]) || crate::rt::ranges_overlap(a[1], b[1])
        })
    }
}

#[derive(Default)]
struct RtBatch {
    ranges: Vec<(u64, u64)>,
    top: bool,
}

impl Pending {
    /// Use the process-wide opt-in once, then keep the answer on each host list.
    /// The default path must not read an atomic in draw/dispatch/copy/wait hot paths.
    pub(crate) fn from_switch() -> Self {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        // Remove the opt-in if independent runs show no gain on native and Proton.
        static COPIES: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let rt = *ENABLED.get_or_init(|| larp_core::switch::on("LARP_D3D12_DEFERRED_RT_BARRIERS"));
        let copies = *COPIES.get_or_init(|| larp_core::switch::on("LARP_BATCH_COPY_BARRIERS"));
        let lazy = lazy_enabled();
        static COMPUTE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        Self {
            compiler: crate::barrier_compiler::enabled(),
            compute_copy: *COMPUTE.get_or_init(|| larp_core::switch::on("LARP_COMPUTE_COPY_DIRECT")),
            // A list made open records at once.
            grids_at: crate::shadow::grids_mark().into(),
            lazy: lazy.then(|| Box::new(LazyQueue::new())),
            ..Self::with_copies(rt, copies)
        }
    }

    fn with_copies(enabled: bool, copies: bool) -> Self {
        Self { work: copies.then(Box::default), ..Self::with_deferred(enabled) }
    }

    #[cfg(test)]
    pub(crate) fn with_lazy(lazy: bool) -> Self {
        Self { lazy: lazy.then(|| Box::new(LazyQueue::new())), ..Self::default() }
    }

    /// Whether `LARP_LAZY_BARRIERS=1` is active on this list.
    #[inline]
    pub(crate) fn is_lazy(&self) -> bool {
        self.lazy.is_some()
    }

    #[cfg(test)]
    pub(crate) fn lazy_non_empty(&self) -> bool {
        self.lazy
            .as_ref()
            .is_some_and(|l| l.non_empty.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// Whether to resolve copy storage for hazard checks.
    pub(crate) fn batch_copies(&self) -> bool {
        self.work.is_some()
    }

    pub(crate) fn with_deferred(enabled: bool) -> Self {
        Self { enabled, ..Self::default() }
    }

    #[inline]
    pub(crate) fn is_enabled(&self) -> bool {
        self.enabled
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RtBatch> {
        self.batch.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Discard pending work when the recording itself is discarded.
    pub(crate) fn clear(&self) {
        // The next recording begins behind this: once a list, off every hot path.
        self.grids_at.store(crate::shadow::grids_mark(), std::sync::atomic::Ordering::Relaxed);
        if let Some(lazy) = &self.lazy {
            lazy.clear();
        }
        if let Some(w) = &self.work {
            w.take_copies();
        }
        if !self.enabled {
            return;
        }
        if self.active.load(std::sync::atomic::Ordering::Relaxed) {
            let mut batch = self.lock();
            self.active.store(false, std::sync::atomic::Ordering::Relaxed);
            batch.ranges.clear();
        }
    }
}

/// Order a build or copy when deferred RT batching is enabled: reserve its
/// post barrier so adjacent same-level operations with disjoint scratch, AS
/// and pool ranges can share it. When disabled, this is a no-op and callers
/// record legacy UAV barriers directly.
pub(crate) fn begin_rt(list: &HostList, top: bool, ranges: impl Iterator<Item = (u64, u64)> + Clone) {
    flush_work(list);
    flush_lazy(list);
    let pending = &list.pending_barriers;
    if !pending.enabled {
        return;
    }
    if pending.active.load(std::sync::atomic::Ordering::Relaxed) {
        let mut batch = pending.lock();
        let room = MAX_RT_RANGES - batch.ranges.len();
        if pending.active.load(std::sync::atomic::Ordering::Relaxed)
            && batch.top == top
            && room != 0
            && ranges.clone().enumerate().all(|(i, r)| {
                i < room && !batch.ranges.iter().any(|&old| crate::rt::ranges_overlap(r, old))
            })
        {
            batch.ranges.extend(ranges);
            return;
        }
    }
    flush(list);
    rt_before(list);
    let mut batch = pending.lock();
    batch.top = top;
    batch.ranges.clear();
    // A single large build run can exceed the limit. A full batch always
    // flushes before the next run, so no later check relies on the omitted tail.
    batch.ranges.extend(ranges.take(MAX_RT_RANGES));
    pending.active.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// Also used between overlapping scratch or destination writes in a build run.
pub(crate) fn rt_before(list: &HostList) {
    let shading = if list.compute_list { SYNC_COMPUTE_SHADING } else { SYNC_ALL_SHADING };
    let g = Global {
        // Earlier shaders may still read the positions being overwritten.
        sync: [SYNC_BUILD_RTAS | SYNC_COPY_RTAS | shading | SYNC_COPY, RT_STAGES],
        access: [
            RT_WRITES | ACCESS_RTAS_READ | ACCESS_SHADER_RESOURCE | ACCESS_COPY_DEST,
            RT_WRITES | ACCESS_RTAS_READ | ACCESS_SHADER_RESOURCE,
        ],
    };
    list.noted_barrier();
    record(&list.list7, &[g], &[]);
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_RT_BEFORE);
}

/// Order prior writes to the instance array and atomic counters before reuse.
pub(crate) fn instance_wait(list: &HostList) {
    let g = Global {
        sync: [SYNC_COMPUTE_SHADING; 2],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS],
    };
    list.noted_barrier();
    record(&list.list7, &[g], &[]);
    #[cfg(feature = "diagnostics")]
    other_barrier(list);
}

const MAX_SIDES: usize = 64;
type CopyRun = smallvec::SmallVec<[CopySide; MAX_SIDES]>;

impl Work {
    fn take_copies(&self) -> Option<CopyRun> {
        use std::sync::atomic::Ordering::Relaxed;
        if !self.copying.load(Relaxed) {
            return None;
        }
        self.copying.store(false, Relaxed);
        Some(self.copies.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect())
    }
}

/// Attach both directional targets or neither. The list pins the handles
/// through execution when recording the first barrier for this pair.
pub(crate) fn owned_pair(sides: [CopySide; 2], src: &crate::shadow::Shadow,
    dst: &crate::shadow::Shadow) -> [CopySide; 2] {
    owned_pair_with(sides, src, dst, narrow_buffers(), narrow_fed_barriers())
}

fn owned_pair_with(mut sides: [CopySide; 2], src: &crate::shadow::Shadow,
    dst: &crate::shadow::Shadow, narrow: bool, allow_grids: bool) -> [CopySide; 2] {
    if narrow && src.buffer != dst.buffer
        && let Some((a, Some(b))) = copy_scopes(Wait::CopyBefore, false)
        && copy_allows_with(src, a, allow_grids) && copy_allows_with(dst, b, allow_grids)
    {
        sides[0].target = Some(src.buffer.clone());
        sides[1].target = Some(dst.buffer.clone());
        if allow_grids {
            src.for_each_grid_buffer(|res| sides[0].aliases.push(res.clone()));
            dst.for_each_grid_buffer(|res| sides[1].aliases.push(res.clone()));
        }
    }
    sides
}

/// Origin of an owned copy wait for diagnostic attribution.
#[derive(Clone, Copy)]
pub(crate) enum CopySite {
    #[cfg(feature = "diagnostics")]
    Owned,
    FootprintUpload,
    ReadBack,
    IntoBlock,
}

/// Immediate completion for copies outside a deferred run.
pub(crate) enum CopyEnd {
    Deferred,
    Global(CopySite),
    Mixed([CopySide; 2]),
}

impl CopyEnd {
    /// Finish immediately unless the run owns the trailing wait.
    pub(crate) fn finish(self, list: &HostList) {
        match self {
            Self::Deferred => {}
            Self::Global(_site) => {
                #[cfg(feature = "diagnostics")]
                stats::copy_wait(false, _site);
                wait(list, Wait::CopyAfter);
            }
            Self::Mixed(pair) => finish_run(list, &pair),
        }
    }
}

/// Unaligned uploads pass through a temporary resource with its own transition.
pub(crate) fn footprint_before(list: &HostList) {
    #[cfg(feature = "diagnostics")]
    stats::copy_wait(false, CopySite::FootprintUpload);
    wait(list, Wait::CopyBefore);
}

/// Both resources must be independent. A missing layout still permits global batching.
pub(crate) fn mixed_copy(list: &HostList, site: CopySite, sides: Option<[CopySide; 2]>,
    buffer: &ID3D12Resource, shadow: Option<&crate::shadow::Shadow>,
    texture: Option<(&ID3D12Resource, u32, u32)>) -> CopyEnd {
    let upload = matches!(site, CopySite::FootprintUpload);
    let mut sides = sides.filter(|[a, b]| !a.meets(b));
    if let Some(pair) = &mut sides {
        #[cfg(feature = "diagnostics")]
        for side in &mut *pair { side.site = site; }
        let i = usize::from(!upload);
        let access = if upload { ACCESS_COPY_DEST } else { ACCESS_COPY_SOURCE };
        let allow_grids = narrow_fed_barriers();
        if narrow_buffers() && let Some((tex, sub, layout)) = texture
            && holds(layout, access)
            && let Some((src, Some(dst))) = copy_scopes(Wait::CopyBefore, false)
            && shadow.map_or_else(|| matches!(site, CopySite::IntoBlock),
                |copy| copy_allows_with(copy, if upload { src } else { dst }, allow_grids))
        {
            pair[i].target = Some(buffer.clone());
            if allow_grids && let Some(copy) = shadow {
                copy.for_each_grid_buffer(|res| pair[i].aliases.push(res.clone()));
            }
            pair[1-i].target = Some(tex.clone());
            pair[1-i].texture = Some((sub, layout));
        }
    }
    if list.pending_barriers.batch_copies() && sides.is_some() {
        if before_copy(list, sides) { return CopyEnd::Deferred }
    } else if let Some(pair) = sides.filter(|p| p[0].target.is_some()) {
        flush(list);
        emit_run(list, Wait::CopyBefore, &pair);
        return CopyEnd::Mixed(pair);
    } else {
        wait(list, Wait::CopyBefore);
    }
    #[cfg(feature = "diagnostics")]
    stats::copy_wait(false, site);
    CopyEnd::Global(site)
}

fn finish_run(list: &HostList, sides: &[CopySide]) {
    emit_run(list, Wait::CopyAfter, sides);
}

fn emit_run(list: &HostList, wait: Wait, sides: &[CopySide]) {
    let narrow = sides.iter().all(|s| s.target.is_some());
    #[cfg(feature = "diagnostics")]
    {
        // Charge shared waits exactly once, to the copy at that edge of the run.
        let edge = if wait == Wait::CopyBefore { 0 } else { sides.len() - 1 };
        stats::copy_wait(narrow, sides[edge].site);
    }
    if !narrow {
        emit_wait(list, wait);
        return;
    }
    let Some((src, Some(dst))) = copy_scopes(wait, false) else { return };
    let mut buffers = smallvec::SmallVec::<[BufferBarrier; MAX_SIDES]>::new();
    let mut textures = smallvec::SmallVec::<[Texture; MAX_SIDES]>::new();
    for (i, side) in sides.iter().enumerate() {
        let resource = side.target.as_ref().expect("checked every target above");
        let g = if i % 2 == 0 { src } else { dst };
        if let Some((sub, layout)) = side.texture {
            if wait == Wait::CopyBefore { list.keep(resource); }
            textures.push(Texture { sync: g.sync, access: g.access, layout: [layout; 2],
                resource: resource.as_raw(), sub: [sub, 0, 0, 0, 0, 0], flags: 0 });
        } else {
            let mut push_unique = |res: &ID3D12Resource| {
                let raw = res.as_raw();
                if !buffers.iter().any(|existing| existing.pResource.as_ref().is_some_and(|r| r.as_raw() == raw)) {
                    if wait == Wait::CopyBefore { list.keep(res); }
                    buffers.push(buffer_barrier(res, g));
                }
            };
            push_unique(resource);
            for alias in &side.aliases {
                push_unique(alias);
            }
        }
    }
    list.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
    list.noted_barrier();
    record_with_buffers(&list.list7, &[], &buffers, &textures);
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, {}): {} buffers, {} textures", wait.name(), buffers.len(), textures.len()));
        recorded(list, wait.site());
        crate::passes::by(wait.site());
    }
}

/// Reserve a copy in the current run. False means the caller must emit
/// CopyAfter immediately. No transition or other GPU work may intervene.
pub(crate) fn before_copy(list: &HostList, sides: Option<[CopySide; 2]>) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    let Some((w, sides)) = list.pending_barriers.work.as_ref()
        .zip(sides.filter(|[a, b]| !a.meets(b)))
    else {
        wait(list, Wait::CopyBefore);
        return false;
    };
    before_buffer_copy(list);
    // Compare both sides with every earlier side, including read/read.
    // Bound the scan and retain the allocation across runs and resets.
    let narrow = sides.iter().all(|s| s.target.is_some());
    let mut run = w.copies.lock().unwrap_or_else(|e| e.into_inner());
    let split = run.len() == MAX_SIDES
        || run.first().is_some_and(|old| old.target.is_some() != narrow)
        || run.iter().any(|old| sides.iter().any(|s| s.meets(old)));
    let previous = split.then(|| run.drain(..).collect::<CopyRun>());
    let first = run.is_empty();
    let before = (first || narrow).then(|| sides.clone());
    run.extend(sides);
    drop(run);
    list.after_full_barrier.store(false, Relaxed);
    if let Some(previous) = previous {
        finish_run(list, &previous);
    }
    // A targeted wait cannot cover a future pair. Order each new pair
    // before its copy, then drain all independent sides together.
    if let Some(before) = before {
        emit_run(list, Wait::CopyBefore, &before);
    }
    w.copying.store(true, Relaxed);
    true
}

/// A potential copy can extend only a copy run.
#[inline]
pub(crate) fn before_buffer_copy(list: &HostList) {
    flush_rt(list);
    flush_lazy(list);
}

/// Drain non-RT work before exposing the list to arbitrary recording hooks.
#[inline]
pub(crate) fn flush_work(list: &HostList) {
    if let Some(w) = &list.pending_barriers.work {
        if let Some(run) = w.take_copies() {
            finish_run(list, &run);
        }
    }
}

/// Drain pending copy runs and RT batches without flushing queued lazy title barriers.
#[inline]
pub(crate) fn flush_non_lazy(list: &HostList) {
    flush_work(list);
    flush_rt(list);
}

/// Whether `LARP_LAZY_BARRIERS=1` is enabled for this process.
#[inline]
pub(crate) fn lazy_enabled() -> bool {
    static LAZY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *LAZY.get_or_init(|| larp_core::switch::on("LARP_LAZY_BARRIERS"))
}

/// Mark producer GPU stages as dirty when `LARP_LAZY_BARRIERS=1` is active.
#[inline]
pub(crate) fn mark_dirty(list: &HostList, stages: u32) {
    if let Some(lazy) = &list.pending_barriers.lazy {
        lazy.mark_dirty_stages(stages);
        list.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
    }
}

/// Enqueues a shader UAV global barrier into the list's [`LazyQueue`] when
/// `LARP_LAZY_BARRIERS=1` is active (narrowing `SYNC_ALL_SHADING` to
/// `SYNC_COMPUTE_SHADING` on compute command lists). Returns `false` when
/// lazy barriers are disabled.
#[allow(dead_code)]
pub(crate) fn enqueue_uav_global(list: &HostList) -> bool {
    let Some(lazy) = &list.pending_barriers.lazy else {
        return false;
    };
    let mut g = Global {
        sync: [SYNC_ALL_SHADING, SYNC_ALL_SHADING],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
    };
    if list.compute_list {
        compute_scope(&mut g.sync);
    }
    list.invalidate_reads();
    let mut batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
    batch.globals.push(g);
    coalesce_globals_vec(&mut batch.globals);
    lazy.non_empty.store(true, std::sync::atomic::Ordering::Relaxed);
    true
}

/// Records a single enhanced whole-buffer barrier directly on `list7` without
/// flushing the list's lazy barrier queue or modifying `dirty_stages`.
pub(crate) fn record_buffer_barrier(
    list7: &ID3D12GraphicsCommandList7,
    resource: &ID3D12Resource,
    sync: [u32; 2],
    access: [u32; 2],
) {
    let barrier = buffer_barrier(resource, Global { sync, access });
    record_with_buffers(list7, &[], &[barrier], &[]);
}

/// The barrier ahead of the layer's own copy out of `resource`, for [`around_copy_reads`].
pub(crate) fn before_copy_read(resource: &ID3D12Resource) -> BufferBarrier {
    buffer_barrier(resource, Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COPY_SOURCE] })
}

/// The global barriers ahead of a copy out of memory that shaders and copies may have written, and
/// behind it. The first names those accesses: with any access to any ([`Wait::CopyBefore`]) an
/// NVIDIA card copied before the shader had written.
static AROUND_COPY_READS: [Global; 2] = [
    Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST, ACCESS_COPY_SOURCE] },
    Global { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_SOURCE, ACCESS_COMMON] },
];

/// Records `copies`, the layer's own copies out of buffers, on `list`, one of the layer's own
/// lists: behind whatever wrote the buffers of `before` ([`before_copy_read`]) and ahead of
/// whatever writes them next. With `all`, behind and ahead of what is done to any memory: for
/// buffers that may share theirs. It takes more than a UAV barrier: that orders accesses through
/// unordered access views alone, and a copy's read is none.
pub(crate) fn around_copy_reads(
    list: &ID3D12GraphicsCommandList,
    before: &mut [BufferBarrier],
    all: bool,
    copies: impl FnOnce(),
) {
    let list7 = match list.cast::<ID3D12GraphicsCommandList7>() {
        Ok(list7) => list7,
        Err(e) => crate::host::fail(format_args!("a host list is no ID3D12GraphicsCommandList7 ({e})")),
    };
    let [ahead, behind] = AROUND_COPY_READS.each_ref().map(|g| if all { std::slice::from_ref(g) } else { &[] });
    record_with_buffers(&list7, ahead, before, &[]);
    copies();
    // The way back: the same buffers, each scope and access the other way round.
    for b in before.iter_mut() {
        std::mem::swap(&mut b.SyncBefore, &mut b.SyncAfter);
        std::mem::swap(&mut b.AccessBefore, &mut b.AccessAfter);
    }
    record_with_buffers(&list7, behind, before, &[]);
}

/// Before [`HostList::card_constants_at_padded`] copies from `shadow.buffer`
/// under `LARP_LAZY_BARRIERS=1`: orders prior UAV writes to `shadow.buffer`
/// before `SYNC_COPY` using an Enhanced Barrier, or elides the barrier when no
/// UAV-writing stage is dirty for `SYNC_COPY`.
pub(crate) fn card_constants_before_copy(
    list: &HostList,
    shadow: &crate::shadow::Shadow,
    address: u64,
    end: u64,
    slab: &ID3D12Resource,
    slab_readable: bool,
) {
    use std::sync::atomic::Ordering::Relaxed;
    let Some(lazy) = &list.pending_barriers.lazy else {
        return;
    };
    let shading = if list.compute_list { SYNC_COMPUTE_SHADING } else { SYNC_ALL_SHADING };
    let slab_raw = slab.as_raw();
    let mut slab_pending_post_copy = false;
    // Flush any deferred title global/texture/buffer barriers before reading
    // `shadow.buffer` so prior copies or FULL barriers order ahead of this copy.
    // Pending append-only `card_constants` slab barriers stay queued so
    // consecutive CBV copies still coalesce.
    if lazy.non_empty.load(Relaxed) {
        let needs_flush = {
            let batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
            slab_pending_post_copy = batch.buffers.iter().any(|b| {
                b.pResource.as_ref().is_some_and(|r| r.as_raw() == slab_raw)
                    && b.SyncBefore.0 as u32 == SYNC_COPY
                    && b.SyncAfter.0 as u32 == shading
                    && b.AccessBefore.0 as u32 == ACCESS_COPY_DEST
            });
            !batch.globals.is_empty() || !batch.textures.is_empty() || batch.has_title_buffer
        };
        if needs_flush {
            emit_lazy(list, lazy);
            slab_pending_post_copy = false;
        }
    }
    // Whole-buffer Enhanced Barrier: if a prior post-copy barrier on `slab`
    // has already been flushed on this list, transition `slab` back from
    // shading reads to `COPY_DEST` before `CopyBufferRegion`.
    if slab_readable && !slab_pending_post_copy {
        let to_copy = Global {
            sync: [shading, SYNC_COPY],
            access: [ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE, ACCESS_COPY_DEST],
        };
        list.keep(slab);
        record_with_buffers(&list.list7, &[], &[buffer_barrier(slab, to_copy)], &[]);
        #[cfg(feature = "diagnostics")]
        other_barrier(list);
    }
    let uav_dirty = lazy.uav_copy_dirty.load(Relaxed);
    if uav_dirty == 0 {
        return;
    }
    let shading = if list.compute_list { SYNC_COMPUTE_SHADING } else { SYNC_ALL_SHADING };
    let sync_before = if uav_dirty & DIRTY_CLEAR_UAV != 0 {
        shading | DIRTY_CLEAR_UAV
    } else {
        shading
    };
    let g = Global {
        sync: [sync_before, SYNC_COPY],
        access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
    };
    if narrow_shadow_uav(shadow, address, end) {
        list.keep(&shadow.buffer);
        record_with_buffers(&list.list7, &[], &[buffer_barrier(&shadow.buffer, g)], &[]);
    } else {
        record_with_buffers(&list.list7, &[g], &[], &[]);
        let drained_uav = drained_uav_for_copy(g);
        if drained_uav != 0 {
            lazy.uav_copy_dirty.fetch_and(!drained_uav, Relaxed);
        }
    }
    #[cfg(feature = "diagnostics")]
    other_barrier(list);
}

/// After [`HostList::card_constants_at_padded`] copies into the per-list
/// append-only `card_constants` slab `buffer` under `LARP_LAZY_BARRIERS=1`:
/// marks `DIRTY_COPY` and enqueues a deferred Enhanced `D3D12_BUFFER_BARRIER`
/// (`SYNC_COPY -> SYNC_ALL_SHADING` / `SYNC_COMPUTE_SHADING`,
/// `ACCESS_COPY_DEST -> ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE`) into
/// [`LazyQueue`], coalescing multiple CBV copies into one barrier per flush.
pub(crate) fn card_constants_after_copy(list: &HostList, buffer: &ID3D12Resource) {
    use std::sync::atomic::Ordering::Relaxed;
    let Some(lazy) = &list.pending_barriers.lazy else {
        return;
    };
    // Keep `DIRTY_COPY` set so `elide_clean_barriers` in `emit_lazy` never
    // elides this post-copy barrier.
    lazy.mark_dirty_stages(DIRTY_COPY);
    list.after_full_barrier.store(false, Relaxed);
    let shading = if list.compute_list { SYNC_COMPUTE_SHADING } else { SYNC_ALL_SHADING };
    let g = Global {
        sync: [SYNC_COPY, shading],
        access: [ACCESS_COPY_DEST, ACCESS_CONSTANT_BUFFER | ACCESS_SHADER_RESOURCE],
    };
    let raw = buffer.as_raw();
    let needs_flush = if lazy.non_empty.load(Relaxed) {
        let batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
        let already_same = batch.buffers.iter().any(|b| {
            b.pResource.as_ref().is_some_and(|r| r.as_raw() == raw)
                && b.SyncBefore.0 as u32 == g.sync[0]
                && b.SyncAfter.0 as u32 == g.sync[1]
                && b.AccessBefore.0 as u32 == g.access[0]
                && b.AccessAfter.0 as u32 == g.access[1]
        });
        if already_same {
            return;
        }
        batch.buffers.len() >= MOST_RECORDS as usize
            || batch.buffers.iter().any(|b| b.pResource.as_ref().is_some_and(|r| r.as_raw() == raw))
    } else {
        false
    };
    if needs_flush {
        emit_lazy(list, lazy);
    }
    list.keep(buffer);
    let mut batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
    batch.buffers.push(buffer_barrier(buffer, g));
    lazy.non_empty.store(true, Relaxed);
}

/// Record any queued lazy title barriers before GPU work or state reset.
#[inline]
pub(crate) fn flush_lazy(list: &HostList) {
    let Some(lazy) = &list.pending_barriers.lazy else { return };
    if lazy.non_empty.load(std::sync::atomic::Ordering::Relaxed) {
        emit_lazy(list, lazy);
    }
}

#[inline]
fn sync_matches_consumer(sync_after: u32, consumer_sync: u32) -> bool {
    sync_after == SYNC_NONE || sync_after & SYNC_ALL != 0 || sync_after & consumer_sync != 0
}

fn batch_needs_flush_for(batch: &LazyBatch, consumer_sync: u32) -> bool {
    for g in &batch.globals {
        if sync_matches_consumer(g.sync[1], consumer_sync)
            || g.access[0] == ACCESS_NO_ACCESS
            || g.access[1] == ACCESS_NO_ACCESS
        {
            return true;
        }
    }
    for b in &batch.buffers {
        let sync_before = b.SyncBefore.0 as u32;
        let sync_after = b.SyncAfter.0 as u32;
        let access_before = b.AccessBefore.0 as u32;
        let access_after = b.AccessAfter.0 as u32;
        if sync_before == SYNC_NONE
            || sync_matches_consumer(sync_after, consumer_sync)
            || access_before == ACCESS_NO_ACCESS
            || access_after == ACCESS_NO_ACCESS
        {
            return true;
        }
    }
    for t in &batch.textures {
        if t.layout[0] != t.layout[1]
            || t.layout[0] == LAYOUT_UNDEFINED
            || t.layout[1] == LAYOUT_UNDEFINED
            || t.flags != 0
            || t.sync[0] == SYNC_NONE
            || sync_matches_consumer(t.sync[1], consumer_sync)
            || t.access[0] == ACCESS_NO_ACCESS
            || t.access[1] == ACCESS_NO_ACCESS
        {
            return true;
        }
    }
    false
}

/// Record queued lazy barriers only if at least one queued entry targets
/// `consumer_sync` (or carries a layout transition, discard flag, `SYNC_NONE`,
/// or `ACCESS_NO_ACCESS`).
#[inline]
pub(crate) fn flush_lazy_for(list: &HostList, consumer_sync: u32) {
    let Some(lazy) = &list.pending_barriers.lazy else { return };
    if !lazy.non_empty.load(std::sync::atomic::Ordering::Relaxed) {
        return;
    }
    let needs_flush = {
        let batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
        batch_needs_flush_for(&batch, consumer_sync)
    };
    if needs_flush {
        emit_lazy(list, lazy);
    }
}

fn emit_lazy(list: &HostList, lazy: &LazyQueue) {
    use std::sync::atomic::Ordering::Relaxed;
    let mut taken = {
        let mut batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
        if !lazy.non_empty.swap(false, Relaxed) {
            return;
        }
        std::mem::take(&mut *batch)
    };
    let dirty = lazy.load_dirty();
    let new_work = lazy.dirty_since_flush.swap(0, Relaxed);
    {
        let mut buf_drained = lazy.buffer_drained.lock().unwrap_or_else(|e| e.into_inner());
        if new_work != 0 && !buf_drained.is_empty() {
            buf_drained.retain_mut(|(_, slots)| {
                let mut any = 0u32;
                for slot in slots.iter_mut() {
                    *slot &= !new_work;
                    any |= *slot;
                }
                any != 0
            });
        }
        elide_clean_barriers(
            &mut taken.globals,
            &mut taken.buffers,
            &taken.textures,
            dirty,
            lazy.load_received(),
            &buf_drained,
        );
    }
    coalesce_globals_vec(&mut taken.globals);
    let has_any = !taken.globals.is_empty() || !taken.buffers.is_empty() || !taken.textures.is_empty();
    if has_any {
        if !taken.globals.is_empty() || (!taken.buffers.is_empty() && taken.has_title_buffer) {
            list.noted_barrier();
        }
        #[cfg(feature = "diagnostics")]
        crate::passes::by(stats::SITE_TITLE);
        record_with_buffers(&list.list7, &taken.globals, &taken.buffers, &taken.textures);
        #[cfg(feature = "diagnostics")]
        recorded(list, stats::SITE_TITLE);
        for &g in &taken.globals {
            lazy.clear_drained_global(g);
        }
        for t in &taken.textures {
            lazy.note_received(t.sync[0], t.sync[1], TEXTURE_HANDS_ON);
        }
        if !taken.buffers.is_empty() {
            let mut buf_drained = lazy.buffer_drained.lock().unwrap_or_else(|e| e.into_inner());
            for b in &taken.buffers {
                // (Of this buffer only, but the stages after it are not kept by buffer.)
                lazy.note_received(b.SyncBefore.0 as u32, b.SyncAfter.0 as u32, b.AccessAfter.0 as u32);
                let raw = b.pResource.as_ref().map_or(0, |r| r.as_raw() as usize);
                if raw == 0 {
                    continue;
                }
                let drained = drained_producer_stages(b.SyncBefore.0 as u32, b.AccessBefore.0 as u32);
                let consumers = covered_consumer_mask(b.SyncAfter.0 as u32, b.AccessAfter.0 as u32);
                if drained == 0 || consumers == 0 {
                    continue;
                }
                if let Some((_, slots)) = buf_drained.iter_mut().find(|(r, _)| *r == raw) {
                    for (i, slot) in slots.iter_mut().enumerate() {
                        if consumers & (1 << i) != 0 {
                            *slot |= drained;
                        }
                    }
                } else {
                    if buf_drained.len() >= MAX_DRAINED_BUFFERS {
                        buf_drained.remove(0);
                    }
                    let mut slots = [0u32; CONSUMER_COUNT];
                    for (i, slot) in slots.iter_mut().enumerate() {
                        if consumers & (1 << i) != 0 {
                            *slot = drained;
                        }
                    }
                    buf_drained.push((raw, slots));
                }
            }
        }
    }
    taken.globals.clear();
    taken.buffers.clear();
    taken.textures.clear();
    taken.has_title_buffer = false;
    let mut batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
    if batch.globals.capacity() == 0 {
        *batch = taken;
    }
}

/// Drain pending ordering before graphics, compute, copies, another barrier or Close.
#[inline]
pub(crate) fn flush(list: &HostList) {
    flush_work(list);
    flush_rt(list);
    flush_lazy(list);
}

#[inline]
fn flush_rt(list: &HostList) {
    if !list.pending_barriers.enabled {
        return;
    }
    if list.pending_barriers.active.load(std::sync::atomic::Ordering::Relaxed) {
        emit_pending_rt(list);
    }
}

fn emit_pending_rt(list: &HostList) {
    let pending = &list.pending_barriers;
    {
        let mut batch = pending.lock();
        if !pending.active.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        batch.ranges.clear();
    }
    record_rt_after(list);
}

fn record_rt_after(list: &HostList) {
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_RT_AFTER);
    record(&list.list7, &[rt_post_global(list.compute_list)], &[]);
}

/// A wait of the layer's own: what follows it, and why.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wait {
    /// After the clamp's dispatch, before the executions read its scratch
    /// (`crate::indirect`).
    ClampAfter,
    /// The window visibility list and draw arguments must be visible to later work on this queue.
    WindowVisibility,
    /// Before a copy on the card (`crate::list` `copy_owned`, the texture
    /// and buffer copies of memory the GPU owns).
    CopyBefore,
    /// Between the two copies through a list buffer of `copy_owned`.
    CopyBetween,
    /// After a copy on the card.
    CopyAfter,
    /// Before a copy of a ray-tracing structure (`crate::rt` `copied`, a
    /// compaction or a clone).
    StructureCopyBefore,
    /// After a copy of a ray-tracing structure.
    StructureCopyAfter,
    /// Before the byte dump's copies (`LARP_DUMP_DRAW_BYTES`).
    #[cfg(feature = "diagnostics")]
    Dump,
}

impl Wait {
    /// After `CS_DistanceWindowEmissivesCulling` (`a1f6cdf8874960a9`): orders
    /// its compute UAV writes before later work on this queue (refs #3622).
    pub(crate) fn after_compute(hash: &str) -> Option<Self> {
        (hash == "a1f6cdf8874960a9").then_some(Self::WindowVisibility)
    }

    /// The global barrier it is: from the accesses that may have written
    /// what follows reads, to the access that follows.
    /// - After the clamp: its compute writes before; the fetch after.
    /// - Before a copy: earlier accesses, including copies and uploads
    ///   recorded outside this helper; the copy after, named by its sync.
    /// - Between the two copies through a list buffer: the first copy's
    ///   read of a range the second writes.
    /// - After a copy: its reads and writes before; anything after.
    /// - Before a structure copy: the builds and copies of structures that
    ///   wrote its source before; the copy's read after.
    /// - After a structure copy: its write, and earlier builds, before;
    ///   anything after.
    ///
    /// The two structure waits name the copy's own sync. vkd3d-proton turns
    /// that into Vulkan's acceleration-structure copy stage, which a UAV
    /// barrier on the structure does not reach (see `crate::rt` `copied`).
    /// - Before the dump's copies: anything before; the copies after.
    ///
    /// A global barrier whose access before is any (COMMON) has any after:
    /// D3D12 refuses another (the list does not close; vkd3d-proton takes
    /// it), so such a wait names what follows by its sync.
    fn global(self) -> Global {
        match self {
            Wait::ClampAfter => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            },
            Wait::WindowVisibility => Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON],
            },
            Wait::CopyBefore => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
            Wait::CopyBetween => Global { sync: [SYNC_COPY, SYNC_COPY], access: [ACCESS_COPY_SOURCE, ACCESS_COPY_DEST] },
            Wait::CopyAfter => Global { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON] },
            Wait::StructureCopyBefore => Global {
                sync: [SYNC_BUILD_RTAS | SYNC_COPY_RTAS, SYNC_COPY_RTAS],
                access: [ACCESS_RTAS_WRITE, ACCESS_RTAS_READ],
            },
            Wait::StructureCopyAfter => Global {
                sync: [SYNC_COPY_RTAS | SYNC_BUILD_RTAS, SYNC_ALL],
                access: [ACCESS_RTAS_WRITE, ACCESS_COMMON],
            },
            #[cfg(feature = "diagnostics")]
            Wait::Dump => Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COMMON] },
        }
    }

    #[cfg(feature = "diagnostics")]
    fn name(self) -> &'static str {
        match self {
            Wait::ClampAfter => "after a clamp",
            Wait::WindowVisibility => "after the window visibility dispatch",
            Wait::CopyBefore => "before a copy on the card",
            Wait::CopyBetween => "between the copies through a list buffer",
            Wait::CopyAfter => "after a copy on the card",
            Wait::StructureCopyBefore => "before a copy of a ray-tracing structure",
            Wait::StructureCopyAfter => "after a copy of a ray-tracing structure",
            Wait::Dump => "before the dump's copies of the draw above",
        }
    }

    #[cfg(feature = "diagnostics")]
    fn site(self) -> usize {
        match self {
            Wait::ClampAfter => stats::SITE_CLAMP_AFTER,
            Wait::WindowVisibility => stats::SITE_WINDOW_VISIBILITY,
            Wait::CopyBefore => stats::SITE_COPY_BEFORE,
            Wait::CopyBetween => stats::SITE_COPY_BETWEEN,
            Wait::CopyAfter => stats::SITE_COPY_AFTER,
            Wait::StructureCopyBefore => stats::SITE_STRUCTURE_COPY_BEFORE,
            Wait::StructureCopyAfter => stats::SITE_STRUCTURE_COPY_AFTER,
            Wait::Dump => stats::SITE_DUMP,
        }
    }
}

/// Records the wait `wait` of the layer's own into `list`: its global
/// barrier ([`Wait::global`]).
pub(crate) fn wait(list: &HostList, wait: Wait) {
    if wait == Wait::WindowVisibility
        && let Some(lazy) = &list.pending_barriers.lazy
    {
        flush_non_lazy(list);
        list.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
        list.invalidate_reads();
        {
            let mut batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
            batch.globals.push(wait.global());
            coalesce_globals_vec(&mut batch.globals);
            lazy.non_empty.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        #[cfg(feature = "diagnostics")]
        {
            list.note_op(|| format!("wait (ours, {}, lazy): global {}", wait.name(), wait.global().text()));
            recorded(list, wait.site());
            crate::passes::by(wait.site());
        }
        return;
    }
    // The clamp already consumed the dispatch barrier before binding.
    // Its indirect read has no need for the deferred graphics scope.
    if wait != Wait::ClampAfter {
        flush(list);
    }
    emit_wait(list, wait);
}

fn emit_wait(list: &HostList, wait: Wait) {
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        let line = || format!("wait (ours, {}): global {}", wait.name(), wait.global().text());
        if wait == Wait::Dump {
            // (Not the dump's draw's number for what follows.)
            crate::capture::keep_last_op(|| list.note_op(line));
        } else {
            list.note_op(line);
        }
        recorded(list, wait.site());
    }
    #[cfg(feature = "diagnostics")]
    crate::passes::by(wait.site());
    record(&list.list7, &[wait.global()], &[]);
    if let Some(lazy) = &list.pending_barriers.lazy {
        lazy.clear_drained_global(wait.global());
    }
}

/// The title's compute program that sums the auto-exposure histograms: 15 groups adding
/// with atomics into two 1024-byte buffers (256 bins each).
pub(crate) const EXPOSURE_SUMS: &str = "214cae4f6e1ef745";

/// The program dispatched right before [`EXPOSURE_SUMS`] (one group), which writes the same
/// two buffers: by its size and views, the one that clears the bins the other adds into.
/// Named for the record; the wait is by [`EXPOSURE_SUMS`] alone, so it also holds where the
/// two are recorded into different lists.
#[allow(dead_code)]
pub(crate) const EXPOSURE_CLEARS: &str = "d511f57ab09c0a90";

/// The wait ahead of a dispatch of [`EXPOSURE_SUMS`]: compute work that stores through
/// unordered access is done before compute work that reads or stores through it starts.
/// What a UAV barrier of no one resource says, for the compute stage only: nothing of
/// draws, copies or indirect arguments waits (the title's barriers order those), and no
/// texture's layout is named.
pub(crate) const EXPOSURE_WAIT: Global = Global {
    sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
    access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
};

/// `LARP_EXPOSURE_WAIT` as asked: `1` on, `0` off, unset by the host ([`exposure_waits`]).
fn exposure_wait_asked() -> Option<bool> {
    static ASKED: std::sync::OnceLock<Option<bool>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| larp_core::switch::word("LARP_EXPOSURE_WAIT", &["0", "1"]).map(|w| w == "1"))
}

/// Whether a dispatch of the compute program `hash` gets [`EXPOSURE_WAIT`] ahead of it:
/// [`EXPOSURE_SUMS`] only, on an Intel adapter (`intel`: `crate::host::is_intel_vendor`,
/// under Windows and under Wine alike) unless `LARP_EXPOSURE_WAIT` (`asked`) says
/// otherwise. On any other host with the variable unset: never.
fn exposure_waits(asked: Option<bool>, intel: bool, hash: &str) -> bool {
    asked.unwrap_or(intel) && hash.eq_ignore_ascii_case(EXPOSURE_SUMS)
}

/// The title's compute program that meters the exposure from the histograms' sums.
pub(crate) const EXPOSURE_METERS: &str = "e622b718b6d9b057";

/// The wait ahead of a dispatch of [`EXPOSURE_SUMS`] or [`EXPOSURE_METERS`] on an Intel card
/// under Windows: everything recorded before is done, and what it stored is seen, before
/// compute work starts. The title's own barrier there names shader-resource access before
/// it, which does not wait for the stores through unordered access just made. From
/// MaxiMaster3557's cnf-larp-arc-b580 (`0b2cc70e`), which records it on every host.
pub(crate) const EXPOSURE_FLUSH: Global =
    Global { sync: [SYNC_ALL, SYNC_COMPUTE_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] };

/// Whether a dispatch of the compute program `hash` gets [`EXPOSURE_FLUSH`] ahead of it:
/// the two exposure programs, on an Intel card under Windows (`intel_windows`:
/// `crate::host::is_intel`) unless `LARP_EXPOSURE_WAIT` (`asked`) says otherwise. The B580
/// that ran over 40 minutes without losing its device (#2246) had this wait and
/// [`EXPOSURE_WAIT`] both; under Wine (ANV) [`EXPOSURE_WAIT`] alone is what was measured.
fn exposure_flushes(asked: Option<bool>, intel_windows: bool, hash: &str) -> bool {
    asked.unwrap_or(intel_windows)
        && (hash.eq_ignore_ascii_case(EXPOSURE_SUMS) || hash.eq_ignore_ascii_case(EXPOSURE_METERS))
}

/// Ahead of a dispatch of the compute program `hash` on `list`: [`EXPOSURE_FLUSH`] where
/// [`exposure_flushes`] says so, nothing otherwise.
fn exposure_flush(list: &HostList, hash: &str) {
    // Not on Alchemist: two full drains a frame there for a B580 workaround (Arc VI `0801749`).
    if !exposure_flushes(exposure_wait_asked(), crate::host::is_intel() && !crate::host::is_intel_xe_hpg(), hash) {
        return;
    }
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, before an exposure dispatch): global {}", EXPOSURE_FLUSH.text()));
        other_barrier(list);
    }
    #[cfg(not(feature = "diagnostics"))]
    list.note_program(|| "layer: wait before an exposure dispatch (LARP_EXPOSURE_WAIT)".to_owned());
    record(&list.list7, &[EXPOSURE_FLUSH], &[]);
}

/// Ahead of a dispatch of the compute program `hash` on `list`: [`EXPOSURE_FLUSH`] where
/// [`exposure_flushes`] says so, then [`EXPOSURE_WAIT`] where [`exposure_waits`] says so,
/// nothing otherwise.
///
/// The title dispatches [`EXPOSURE_CLEARS`] and then [`EXPOSURE_SUMS`] on the same two
/// histogram buffers with no barrier and no pipeline sync between them, so the layer
/// records none either, and on an Intel Arc card the two can run side by side: the
/// exposure runs away and everything but the HUD turns white, usually from a scene cut on
/// (#1156; B580 on ANV under vkd3d-proton, and reported alike under Windows). emil-011
/// found the pair by bisecting a barrier over 781 compute programs in a replayed capture:
/// a barrier ahead of this one program (313 dispatches) gave the pictures a barrier ahead
/// of every dispatch gave, and an execution-only one was enough; in play, 429 of 969
/// sampled frames were white before and 0 of 768 after. That patch recorded a barrier of
/// everything ([`FULL`]); this one names the compute stage and unordered access only.
/// About one barrier a frame. Why the console needs none there is not known.
pub(crate) fn exposure_wait(list: &HostList, hash: &str) {
    exposure_flush(list, hash);
    if !exposure_waits(exposure_wait_asked(), crate::host::is_intel_vendor(), hash) {
        return;
    }
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, before the exposure histograms' sums): global {}", EXPOSURE_WAIT.text()));
        other_barrier(list);
    }
    record(&list.list7, &[EXPOSURE_WAIT], &[]);
}

/// The dispatches a host list runs with no [`FULL`] barrier of [`compute_run`] between them
/// (`LARP_COMPUTE_RUN`; 0, the default: no limit). Read on NVIDIA's Linux driver only.
fn compute_run_limit(asked: Option<&str>, nvidia_wine: bool) -> u32 {
    if !nvidia_wine {
        return 0;
    }
    asked.and_then(|s| s.trim().parse().ok()).unwrap_or(0)
}

/// Counts `dispatches` recorded as one call in `run`; whether they would take it past `limit`,
/// so that a barrier is due ahead of them.
fn run_is_full(run: &std::sync::atomic::AtomicU32, limit: u32, dispatches: u32) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    // (One thread records a list at a time.)
    let before = run.load(Relaxed);
    let full = before != 0 && before.saturating_add(dispatches) > limit;
    run.store(if full { dispatches } else { before.saturating_add(dispatches) }, Relaxed);
    full
}

/// Right ahead of `dispatches` title dispatches recorded as one call on `list`, direct or
/// indirect: with `LARP_COMPUTE_RUN=n`, a [`FULL`] barrier after every n dispatches. (An
/// indirect call counts as the most it may run; nothing can go between those.)
///
/// RTX 40 and 50 cards under Proton stopped in long runs of dispatches (Xid 13,
/// `SKEDCHECK36_DEPENDENCE_COUNTER_UNDERFLOW`), whichever
/// program was at the place; with 64 the same scenes passed. It only orders more than the
/// title asks for. By OpusOfRivia (vodka #3517).
pub(crate) fn compute_run(list: &HostList, dispatches: u32) {
    static LIMIT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let limit = *LIMIT.get_or_init(|| {
        let asked = std::env::var("LARP_COMPUTE_RUN").ok();
        let limit = compute_run_limit(asked.as_deref(), crate::host::host_vendor() == 0x10DE && crate::host::on_wine());
        if limit != 0 {
            tracing::info!("compute runs: a full barrier after every {limit} dispatches of a list (LARP_COMPUTE_RUN)");
        }
        limit
    });
    if limit == 0 || !run_is_full(&list.compute_run, limit, dispatches) {
        return;
    }
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, LARP_COMPUTE_RUN): global {}", FULL.text()));
        other_barrier(list);
    }
    record(&list.list7, &[FULL], &[]);
}

/// D3D12 requires the whole buffer even for a subrange of title memory.
fn buffer_barrier(resource: &ID3D12Resource, g: Global) -> windows::Win32::Graphics::Direct3D12::D3D12_BUFFER_BARRIER {
    use windows::Win32::Graphics::Direct3D12::*;
    D3D12_BUFFER_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC(g.sync[0] as i32),
        SyncAfter: D3D12_BARRIER_SYNC(g.sync[1] as i32),
        AccessBefore: D3D12_BARRIER_ACCESS(g.access[0] as i32),
        AccessAfter: D3D12_BARRIER_ACCESS(g.access[1] as i32),
        // SAFETY: borrow the COM pointer without releasing it, as in uav_barrier_for.
        pResource: std::mem::ManuallyDrop::new(Some(unsafe { std::mem::transmute_copy(resource) })),
        Offset: 0,
        Size: u64::MAX,
    }
}

fn narrow_buffers_for(override_val: Option<bool>, is_nvidia: bool) -> bool {
    override_val.unwrap_or(is_nvidia)
}

// Cache only the switch: the adapter may still be unknown on the first call.
fn narrow_buffers() -> bool {
    use crate::hwinfo::Vendor;
    static OVERRIDE: std::sync::LazyLock<Option<bool>> =
        std::sync::LazyLock::new(|| larp_core::switch::asked("LARP_NARROW_BUFFERS"));
    narrow_buffers_for(*OVERRIDE, Vendor::of(crate::host::host_vendor()) == Vendor::Nvidia)
}

/// Opt-in (`LARP_SCOPED_RT_BARRIERS=1`, default off): narrow global
/// `pResource=null` RT/prelude UAV barriers to exact touched resources where
/// known and narrow/skip indirect card-budget zero/readback barriers.
/// Promote to default or remove once Windows NVIDIA, Windows AMD, and
/// Wine/Proton A/B runs confirm no regression.
#[inline]
pub(crate) fn scoped_rt_barriers() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| larp_core::switch::on("LARP_SCOPED_RT_BARRIERS"))
}

fn budget_buffer_scope(after_zero: bool) -> Global {
    if after_zero {
        Global {
            sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_UNORDERED_ACCESS],
        }
    } else {
        Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
        }
    }
}

/// Whether `resource` can use a scoped enhanced buffer barrier for the
/// indirect card-budget zero/readback transitions (`zero_card_budget` /
/// `card_budget_out`).
pub(crate) fn budget_buffer_barrier_eligible(resource: &ID3D12Resource, after_zero: bool) -> bool {
    host_buffer_allows(resource, budget_buffer_scope(after_zero))
}

/// Record one scoped enhanced buffer barrier on the list's card-budget buffer:
/// `after_zero = true` orders `WriteBufferImmediate` (`COPY_DEST`) before
/// compute UAV atomics; `after_zero = false` orders compute UAV atomics before
/// `CopyBufferRegion` (`COPY_SOURCE`).
pub(crate) fn record_budget_buffer_barrier(list: &HostList, resource: &ID3D12Resource, after_zero: bool) {
    let g = budget_buffer_scope(after_zero);
    let barrier = buffer_barrier(resource, g);
    record_with_buffers(&list.list7, &[], &[barrier], &[]);
    #[cfg(feature = "diagnostics")]
    other_barrier(list);
}

// Remove together with the buffer switch after cross-platform parity checks.
fn narrow_ownedslab() -> bool {
    static ENABLED: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| larp_core::switch::asked("LARP_NARROW_OWNEDSLAB").unwrap_or(true));
    *ENABLED
}

// Default-on fed-heap barrier narrowing: emits per-buffer barriers for `copy.buffer`
// plus every initialized `on_element` alias instead of a global barrier.
// Set `LARP_NARROW_FED_BARRIERS=0` to fall back to global barriers.
fn narrow_fed_barriers() -> bool {
    static ENABLED: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| narrow_fed_barriers_from(larp_core::switch::asked("LARP_NARROW_FED_BARRIERS")));
    *ENABLED
}

const fn narrow_fed_barriers_from(asked: Option<bool>) -> bool {
    match asked {
        Some(v) => v,
        None => true,
    }
}

/// Whether a fed heap got a buffer on another element grid
/// (`Shadow::on_element`) since `list`'s recording began: the list goes to
/// the card in an `ExecuteCommandLists` call of its own then
/// (`crate::host` `Scopes::alone`).
///
/// A narrowed barrier names the fed heap's buffer and the grid buffers there
/// are when it is recorded, or when its copy pair is made ([`owned_pair`]).
/// One placed later is in none of them, and the title's next view may read
/// through it the bytes a copy of this list wrote through the heap's own
/// buffer. The enhanced barriers specification asks for a barrier between
/// the two only within one `ExecuteCommandLists` scope ("Resource Aliasing":
/// waiting and flushing are "not needed if the access occurred in a different
/// `ExecuteCommandLists` scope"; "Barrier-Free Access": a buffer's first
/// access in a scope needs none). So:
/// - Lists whose recording saw no buffer placed share a scope as before:
///   every buffer a list of that scope reads through was placed before each
///   of them began, and is in each of their barriers.
/// - A list that saw one placed runs alone. Inside it the order of recording
///   holds: a view of the new buffer exists only behind its placing, so every
///   barrier that lacks the buffer lies ahead of the list's first read through
///   it, which is then the buffer's first access in the scope; the barrier
///   itself still flushed the write through the heap's own buffer and waited
///   for the stages it names, as the global barrier would have.
///
/// The count is the process's, not one heap's: a buffer placed on any fed
/// heap cuts, which is a handful of times in a session. A recording that
/// began while another thread was placing one counts as having seen it
/// (`crate::shadow::grids_mark`). Always false with
/// `LARP_NARROW_FED_BARRIERS=0`, where every such barrier is global.
pub(crate) fn grid_made_since(list: &HostList) -> bool {
    narrow_fed_barriers() && list.pending_barriers.grid_made_since(crate::shadow::grids_begun())
}

impl Pending {
    fn grid_made_since(&self, begun: u64) -> bool {
        crate::shadow::grids::stale(self.grids_at.load(std::sync::atomic::Ordering::Relaxed), begun)
    }
}

fn slab_policy(slab: bool, enabled: bool) -> Result<(), Fallback> {
    if slab && !enabled { Err(Fallback::Disabled) } else { Ok(()) }
}

// A self-copy reads first, changes direction after the intermediate
// buffer's own transition, and ends with only a write to the original.
fn copy_scopes(wait: Wait, same: bool) -> Option<(Global, Option<Global>)> {
    let mut src = wait.global();
    let mut dst = src;
    match wait {
        Wait::CopyBefore => {
            src.access[1] = ACCESS_COPY_SOURCE;
            dst.access[1] = ACCESS_COPY_DEST;
        }
        Wait::CopyBetween if same => return Some((src, None)),
        Wait::CopyAfter => {
            src.access[0] = ACCESS_COPY_SOURCE;
            dst.access[0] = ACCESS_COPY_DEST;
            if same {
                return Some((dst, None));
            }
        }
        _ => return None,
    }
    Some((src, (!same).then_some(dst)))
}

fn compute_scopes() -> [Global; 2] {
    [ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS].map(|access| Global {
        sync: [SYNC_ALL, SYNC_COMPUTE_SHADING],
        access: [ACCESS_COMMON, access],
    })
}

/// Whether both buffers satisfy the non-aliased default-heap and resource-flag
/// requirements for a direct compute copy.
pub(crate) fn compute_allowed(src: &crate::shadow::Shadow, dst: &crate::shadow::Shadow) -> bool {
    compute_allowed_with(src, dst, narrow_fed_barriers())
}

fn compute_allowed_with(src: &crate::shadow::Shadow, dst: &crate::shadow::Shadow, allow_grids: bool) -> bool {
    let [a, b] = compute_scopes();
    copy_allows_with(src, a, allow_grids) && copy_allows_with(dst, b, allow_grids)
}

/// Compute copies are separate from pending COPY runs. Order both WAR and RAW.
pub(crate) fn compute_edge(list: &HostList, src: &crate::shadow::Shadow, dst: &crate::shadow::Shadow, after: bool) {
    compute_edge_with(list, src, dst, after, narrow_fed_barriers());
}

fn compute_edge_with(
    list: &HostList,
    src: &crate::shadow::Shadow,
    dst: &crate::shadow::Shadow,
    after: bool,
    allow_grids: bool,
) {
    if !after {
        flush(list);
        list.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
    }
    let [a, b] = compute_scopes().map(|mut g| {
        if after {
            g.sync.reverse();
            g.access.reverse();
        }
        g
    });
    list.noted_barrier();
    if !allow_grids || (!src.has_grids() && !dst.has_grids()) {
        if !after {
            list.keep(&src.buffer);
            list.keep(&dst.buffer);
        }
        record_with_buffers(
            &list.list7,
            &[],
            &[buffer_barrier(&src.buffer, a), buffer_barrier(&dst.buffer, b)],
            &[],
        );
    } else {
        thread_local! {
            static COMPUTE_BARRIERS: std::cell::RefCell<Vec<BufferBarrier>> = Default::default();
        }
        COMPUTE_BARRIERS.with_borrow_mut(|buffers| {
            buffers.clear();
            let mut push_unique = |res: &ID3D12Resource, scope: Global, is_alias: bool| {
                let raw = res.as_raw();
                if !buffers.iter().any(|existing| existing.pResource.as_ref().is_some_and(|r| r.as_raw() == raw)) {
                    // Always retain aliases even when `after == true`, because another thread
                    // may initialize a new `on_element` alias between pre- and post-dispatch.
                    if !after || is_alias {
                        list.keep(res);
                    }
                    buffers.push(buffer_barrier(res, scope));
                }
            };
            push_unique(&src.buffer, a, false);
            src.for_each_grid_buffer(|res| push_unique(res, a, true));
            push_unique(&dst.buffer, b, false);
            dst.for_each_grid_buffer(|res| push_unique(res, b, true));
            record_with_buffers(&list.list7, &[], buffers, &[]);
        });
    }
    #[cfg(feature = "diagnostics")]
    other_barrier(list);
}

#[cfg(test)]
fn copy_allows(copy: &crate::shadow::Shadow, g: Global) -> bool {
    copy_allows_with(copy, g, false)
}

/// Whether `copy` can use narrowed buffer barriers for a copy wait of scope `g`.
/// When `allow_grids` is true, fed-heap copies (`fed()` / `has_grids()`) are
/// permitted because `Shadow::fed_copy` has no staging/carded/pool/slab/pieces
/// aliasing—only `on_element` placed grid buffers in its heap, which the caller
/// must also include in the barrier batch.
fn copy_allows_with(copy: &crate::shadow::Shadow, g: Global, allow_grids: bool) -> bool {
    if (!allow_grids && (copy.has_grids() || copy.fed()))
        || copy.aliased_pool()
        || copy.pieces_buffer()
        || copy.window()
        || copy.carded()
        || slab_policy(copy.in_slab(), narrow_ownedslab()).is_err()
        || !host_buffer_allows(&copy.buffer, g)
    {
        return false;
    }
    if allow_grids && copy.has_grids() {
        let mut ok = true;
        copy.for_each_grid_buffer(|res| {
            if ok && !host_buffer_allows(res, g) {
                ok = false;
            }
        });
        if !ok {
            return false;
        }
    }
    true
}

/// Order an owned copy, retaining global ordering for alternate views of the same memory.
pub(crate) fn copy_buffers(list: &HostList, wait: Wait, src: &crate::shadow::Shadow, dst: &crate::shadow::Shadow) {
    copy_buffers_with(list, wait, src, dst, narrow_buffers(), narrow_fed_barriers());
}

fn copy_buffers_with(
    list: &HostList,
    wait: Wait,
    src: &crate::shadow::Shadow,
    dst: &crate::shadow::Shadow,
    narrow: bool,
    allow_grids: bool,
) {
    list.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
    let scopes = copy_scopes(wait, src.buffer == dst.buffer)
        .filter(|&(a, b)| narrow && copy_allows_with(src, a, allow_grids) && b.is_none_or(|g| copy_allows_with(dst, g, allow_grids)));
    #[cfg(feature = "diagnostics")]
    stats::copy_wait(scopes.is_some(), CopySite::Owned);
    let Some((a, b)) = scopes else {
        self::wait(list, wait);
        return;
    };
    flush(list);
    list.noted_barrier();
    if !allow_grids || (!src.has_grids() && b.is_none_or(|_| !dst.has_grids())) {
        list.keep(&src.buffer);
        let first = buffer_barrier(&src.buffer, a);
        if let Some(b) = b {
            list.keep(&dst.buffer);
            record_with_buffers(&list.list7, &[], &[first, buffer_barrier(&dst.buffer, b)], &[]);
        } else {
            record_with_buffers(&list.list7, &[], &[first], &[]);
        }
    } else {
        thread_local! {
            static COPY_BARRIERS: std::cell::RefCell<Vec<BufferBarrier>> = Default::default();
        }
        COPY_BARRIERS.with_borrow_mut(|buffers| {
            buffers.clear();
            let mut push_unique = |res: &ID3D12Resource, scope: Global| {
                let raw = res.as_raw();
                if !buffers.iter().any(|existing| existing.pResource.as_ref().is_some_and(|r| r.as_raw() == raw)) {
                    list.keep(res);
                    buffers.push(buffer_barrier(res, scope));
                }
            };
            push_unique(&src.buffer, a);
            src.for_each_grid_buffer(|res| push_unique(res, a));
            if let Some(b) = b {
                push_unique(&dst.buffer, b);
                dst.for_each_grid_buffer(|res| push_unique(res, b));
            }
            record_with_buffers(&list.list7, &[], buffers, &[]);
        });
    }
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, {}): copy buffers", wait.name()));
        recorded(list, wait.site());
        crate::passes::by(wait.site());
    }
}

pub(crate) type BufferBarrier = windows::Win32::Graphics::Direct3D12::D3D12_BUFFER_BARRIER;

/// Order a complete set of host buffers, retaining the global wait for
/// unknown targets, unsupported scopes and the opt-out.
pub(crate) fn record_buffer_wait(list: &HostList, wait: Wait, resources: &[&ID3D12Resource]) {
    let g = wait.global();
    list.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
    let window = wait == Wait::WindowVisibility
        && (list.pending_barriers.compiler || list.pending_barriers.is_lazy());
    if (!window && !narrow_buffers()) || resources.is_empty() || !buffer_access_for(g, list.pending_barriers.is_lazy())
        || resources.iter().any(|r| !host_buffer_allows(r, g))
    {
        self::wait(list, wait);
        return;
    }
    if wait == Wait::WindowVisibility
        && let Some(lazy) = &list.pending_barriers.lazy
    {
        flush_non_lazy(list);
        list.invalidate_reads();
        thread_local! {
            static LAZY_WAITS: std::cell::RefCell<Vec<BufferBarrier>> = Default::default();
        }
        LAZY_WAITS.with_borrow_mut(|buffers| {
            buffers.clear();
            for (i, &resource) in resources.iter().enumerate() {
                if !resources[..i].contains(&resource) {
                    list.keep(resource);
                    buffers.push(buffer_barrier(resource, g));
                }
            }
            let needs_flush = if lazy.non_empty.load(std::sync::atomic::Ordering::Relaxed) {
                let batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
                !can_merge_buffers(&batch.buffers, buffers)
            } else {
                false
            };
            if needs_flush {
                emit_lazy(list, lazy);
            }
            let mut batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
            if !buffers.is_empty() {
                batch.has_title_buffer = true;
                if batch.buffers.is_empty() {
                    batch.buffers.append(buffers);
                } else {
                    merge_buffers(&mut batch.buffers, buffers);
                }
                lazy.non_empty.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        });
        #[cfg(feature = "diagnostics")]
        {
            list.note_op(|| format!("wait (ours, {}, lazy): buffer {}", wait.name(), g.text()));
            recorded(list, wait.site());
            crate::passes::by(wait.site());
        }
        return;
    }
    // The clamp dispatch already consumed pending work before binding.
    if wait != Wait::ClampAfter {
        flush(list);
    }
    list.noted_barrier();
    thread_local! {
        static WAITS: std::cell::RefCell<Vec<BufferBarrier>> = Default::default();
    }
    WAITS.with_borrow_mut(|buffers| {
        buffers.clear();
        for (i, &resource) in resources.iter().enumerate() {
            if !resources[..i].contains(&resource) {
                list.keep(resource);
                buffers.push(buffer_barrier(resource, g));
            }
        }
        record_with_buffers(&list.list7, &[], buffers, &[]);
    });
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, {}): buffer {}", wait.name(), g.text()));
        recorded(list, wait.site());
        crate::passes::by(wait.site());
    }
}

/// Order the clamp's output for ExecuteIndirect. The dispatch already
/// consumed the pending RT wait. Budget updates are atomic across clamps.
pub(crate) fn clamp_after(list: &HostList, dst: &ID3D12Resource) {
    if list.pending_barriers.is_lazy() {
        let g = Wait::ClampAfter.global();
        clamp_after_lazy(list, dst, narrow_buffers() && host_buffer_allows(dst, g));
        return;
    }
    record_buffer_wait(list, Wait::ClampAfter, &[dst]);
}

fn clamp_after_lazy(list: &HostList, dst: &ID3D12Resource, eligible: bool) {
    if !eligible {
        wait(list, Wait::ClampAfter);
        return;
    }
    let g = Wait::ClampAfter.global();
    list.after_full_barrier.store(false, std::sync::atomic::Ordering::Relaxed);
    list.noted_barrier();
    list.keep(dst);
    record_buffer_barrier(&list.list7, dst, g.sync, g.access);
    #[cfg(feature = "diagnostics")]
    {
        list.note_op(|| format!("wait (ours, {}): buffer {}", Wait::ClampAfter.name(), g.text()));
        recorded(list, Wait::ClampAfter.site());
        crate::passes::by(Wait::ClampAfter.site());
    }
}

fn record(list7: &ID3D12GraphicsCommandList7, globals: &[Global], textures: &[Texture]) {
    record_with_buffers(list7, globals, &[], textures);
}

/// One group per nonempty kind. The list retains the buffers.
fn record_with_buffers(list7: &ID3D12GraphicsCommandList7, globals: &[Global], buffers: &[BufferBarrier], textures: &[Texture]) {
    use windows::Win32::Graphics::Direct3D12::*;
    let mut groups = [D3D12_BARRIER_GROUP::default(); 3];
    let mut count = 0;
    if !globals.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: globals.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: globals.as_ptr().cast() },
        };
        count += 1;
    }
    if !buffers.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: buffers.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: buffers.as_ptr() },
        };
        count += 1;
    }
    if !textures.is_empty() {
        groups[count] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: textures.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: textures.as_ptr().cast() },
        };
        count += 1;
    }
    if count == 0 {
        return;
    }
    // SAFETY: an open list; `Global` has `D3D12_GLOBAL_BARRIER`'s layout
    // and `Texture` `D3D12_TEXTURE_BARRIER`'s, the barriers outlive the
    // call, and the textures they borrow are held by the caller.
    unsafe { list7.Barrier(&groups[..count]) };
}

/// Whether the host command list ends [`title_groups`] immediately after a
/// full global barrier.
///
/// Only a truly command-empty batch (no barriers, no `twin_out` before, and
/// no `twin_in` after) preserves a prior `after_full`. A non-empty batch
/// leaves the list after a full barrier only when it records solely `[FULL]`
/// with no resource barriers and no trailing `twin_in` pass (a preceding
/// `twin_out` runs before the barrier and is covered by it).
fn after_full_state(
    after_full: bool,
    kept: &[Global],
    has_resources: bool,
    twins: impl IntoIterator<Item = bool>,
) -> bool {
    let (mut has_twin_out, mut has_twin_in) = (false, false);
    for is_in in twins {
        if is_in {
            has_twin_in = true;
        } else {
            has_twin_out = true;
        }
    }
    if kept.is_empty() && !has_resources {
        after_full && !has_twin_out && !has_twin_in
    } else {
        !has_resources && kept == [FULL] && !has_twin_in
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fallback {
    Unknown,
    Split,
    Range,
    Heapfeed,
    Poolheap,
    Pieces,
    RebindCreation,
    RebindTaken,
    RebindBufobj,
    RebindWindow,
    RebindUploaded,
    RebindSpan,
    Carded,
    MergeConflict,
    Scope,
    Disabled,
}

fn normalize_indirect_reads(g: &mut Global, possible: bool) {
    normalize_indirect_reads_for(g, possible, false);
}

fn normalize_indirect_reads_for(g: &mut Global, possible: bool, narrow: bool) {
    if !possible {
        return;
    }
    const SHADING_SYNC: u32 =
        SYNC_ALL | SYNC_ALL_SHADING | SYNC_NON_PIXEL_SHADING | SYNC_COMPUTE_SHADING | 0x8 | 0x10;
    let sync_covers_compute =
        g.sync[1] & (SYNC_ALL | SYNC_ALL_SHADING | if narrow { SYNC_NON_PIXEL_SHADING } else { 0 }) != 0;
    if g.access[1] & ACCESS_INDIRECT_ARGUMENT != 0 {
        if narrow {
            // Texture-only non-COMMON writes (RT / DS / ResolveDest) cannot
            // write an indirect argument buffer; adding ACCESS_SHADER_RESOURCE
            // would create a texture layout conflict and force global_takes()
            // to widen the entire barrier to [ACCESS_COMMON; 2]. Skip adding
            // SYNC_COMPUTE_SHADING too, since it is incompatible with
            // ACCESS_INDIRECT_ARGUMENT alone (Debug Layer id=1331).
            let can_write_buffer =
                g.access[0] == ACCESS_COMMON || g.access[0] & (BUFFER_WRITES | ACCESS_RTAS_WRITE) != 0;
            let mut widened = *g;
            widened.access[1] |= ACCESS_SHADER_RESOURCE;
            if !can_write_buffer && g.global_takes() && !widened.global_takes() {
                return;
            }
            g.access[1] |= ACCESS_SHADER_RESOURCE;
            if g.sync[1] & SHADING_SYNC == 0 {
                g.sync[1] |= SYNC_COMPUTE_SHADING;
            }
        } else {
            g.access[1] |= ACCESS_SHADER_RESOURCE;
        }
    }
    if g.sync[1] & SYNC_EXECUTE_INDIRECT != 0 && !sync_covers_compute {
        g.sync[1] |= SYNC_COMPUTE_SHADING;
    }
}

#[cfg(test)]
fn buffer_scope(r: BufferRecord) -> Result<Global, Fallback> {
    buffer_scope_for(r, true)
}

fn buffer_scope_for(r: BufferRecord, lazy: bool) -> Result<Global, Fallback> {
    use windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT;
    let mut g = Global { sync: r.sync, access: r.access };
    if g.sync.contains(&(D3D12_BARRIER_SYNC_SPLIT.0 as u32)) {
        return Err(Fallback::Split);
    }
    if !g.known() || crate::shadow::in_null_page(r.resource as u64) {
        return Err(Fallback::Unknown);
    }
    for sync in &mut g.sync {
        if *sync & SYNC_ALL != 0 {
            *sync = SYNC_ALL;
        }
    }
    if !buffer_access_for(g, lazy) {
        return Err(Fallback::Scope);
    }
    Ok(g)
}

const BUFFER_WRITES: u32 = ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST | ACCESS_STREAM_OUTPUT;

fn buffer_access(g: Global) -> bool {
    buffer_access_for(g, true)
}

/// Whether a buffer barrier can carry `g`. `lazy`: for a list with
/// `LARP_LAZY_BARRIERS=1`, whose queue also makes barriers of stages the
/// title's records never name (non-pixel shading, ray tracing, the clear of
/// an unordered-access view) and joins the title's across calls, and there
/// every sync bit must have an access it goes with. Without it the answer is
/// the one a list had before the queue existed: the title's records are
/// narrowed or left global exactly as they were.
fn buffer_access_for(g: Global, lazy: bool) -> bool {
    const BUFFER: u32 = (PURE_READ_ACCESSES & !ACCESS_RESOLVE_SOURCE) | BUFFER_WRITES;
    // NONE requires an execution-scope boundary. Keep the title reader's
    // existing elision rather than introducing that promise on a host alias.
    g.sync.into_iter().zip(g.access).all(|(sync, access)| {
        if sync == SYNC_NONE || (sync & SYNC_ALL != 0 && sync != SYNC_ALL) {
            return false;
        }
        if access == ACCESS_NO_ACCESS {
            return true;
        }
        if !lazy {
            // DirectX-Specs, Enhanced Barriers: each access needs a matching sync.
            const DRAW: u32 = 0x2;
            const VERTEX: u32 = SYNC_ALL | DRAW | 0x8 | SYNC_ALL_SHADING;
            const SHADING: u32 = VERTEX | 0x10 | SYNC_COMPUTE_SHADING;
            let supports = |bits, stages| access & bits == 0 || sync & stages != 0;
            return access & !BUFFER == 0
                && (access & BUFFER_WRITES == 0 || access.is_power_of_two())
                && supports(0x1 | ACCESS_STREAM_OUTPUT, VERTEX)
                && supports(0x2 | ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS, SHADING)
                && supports(0x4, SYNC_ALL | DRAW | 0x4)
                && supports(ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, SYNC_ALL | SYNC_COPY)
                && supports(ACCESS_INDIRECT_ARGUMENT, SYNC_ALL | SYNC_EXECUTE_INDIRECT);
        }
        // DirectX-Specs, Enhanced Barriers: each access needs a matching sync,
        // and every non-ALL sync bit must be compatible with at least one bit
        // in a non-COMMON access mask (Debug Layer id=1331).
        const DRAW: u32 = 0x2;
        const VERTEX_STAGES: u32 = DRAW | 0x8 | SYNC_ALL_SHADING | SYNC_NON_PIXEL_SHADING;
        const SHADING_STAGES: u32 = VERTEX_STAGES | 0x10 | SYNC_COMPUTE_SHADING | DIRTY_RAYTRACING;
        const VERTEX: u32 = SYNC_ALL | VERTEX_STAGES;
        const SHADING: u32 = SYNC_ALL | SHADING_STAGES;
        let supports = |bits, stages| access & bits == 0 || sync & stages != 0;
        let access_supported = access & !BUFFER == 0
            && (access & BUFFER_WRITES == 0 || access.is_power_of_two())
            && supports(0x1 | ACCESS_STREAM_OUTPUT, VERTEX)
            && supports(0x2 | ACCESS_SHADER_RESOURCE, SHADING)
            && supports(ACCESS_UNORDERED_ACCESS, SHADING | DIRTY_CLEAR_UAV)
            && supports(0x4, SYNC_ALL | DRAW | 0x4)
            && supports(ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, SYNC_ALL | SYNC_COPY)
            && supports(ACCESS_INDIRECT_ARGUMENT, SYNC_ALL | SYNC_EXECUTE_INDIRECT);
        if !access_supported {
            return false;
        }
        if sync == SYNC_ALL || access == ACCESS_COMMON {
            return true;
        }
        let mut compatible_sync = 0u32;
        if access & (0x1 | ACCESS_STREAM_OUTPUT) != 0 {
            compatible_sync |= VERTEX_STAGES;
        }
        if access & (0x2 | ACCESS_SHADER_RESOURCE) != 0 {
            compatible_sync |= SHADING_STAGES;
        }
        if access & ACCESS_UNORDERED_ACCESS != 0 {
            compatible_sync |= SHADING_STAGES | DIRTY_CLEAR_UAV;
        }
        if access & 0x4 != 0 {
            compatible_sync |= DRAW | 0x4;
        }
        if access & (ACCESS_COPY_SOURCE | ACCESS_COPY_DEST) != 0 {
            compatible_sync |= SYNC_COPY;
        }
        if access & ACCESS_INDIRECT_ARGUMENT != 0 {
            compatible_sync |= SYNC_EXECUTE_INDIRECT;
        }
        sync & !compatible_sync == 0
    })
}

fn host_buffer_allows(resource: &ID3D12Resource, g: Global) -> bool {
    use windows::Win32::Graphics::Direct3D12::*;
    let mut heap = D3D12_HEAP_PROPERTIES::default();
    // SAFETY: both queries borrow a live resource and write only the supplied result.
    let desc = unsafe {
        if resource.GetHeapProperties(Some(&mut heap), None).is_err() {
            return false;
        }
        resource.GetDesc()
    };
    let access = g.access[0] | g.access[1];
    desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER
        && matches!(heap.Type, D3D12_HEAP_TYPE_DEFAULT | D3D12_HEAP_TYPE_CUSTOM)
        && (access & ACCESS_UNORDERED_ACCESS == 0 || desc.Flags.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS))
        && (access & ACCESS_SHADER_RESOURCE == 0 || !desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE))
}

fn merge_scope(a: Global, b: Global) -> Option<Global> {
    merge_scope_for(a, b, true)
}

fn merge_scope_for(mut a: Global, b: Global, lazy: bool) -> Option<Global> {
    for i in 0..2 {
        if (a.access[i] == ACCESS_NO_ACCESS) != (b.access[i] == ACCESS_NO_ACCESS) {
            return None;
        }
        a.sync[i] |= b.sync[i];
        if a.sync[i] & SYNC_ALL != 0 {
            a.sync[i] = SYNC_ALL;
        }
        // Buffers have no layout. COMMON covers all buffer accesses,
        // including incompatible writes, but cannot express deactivation.
        let union = a.access[i] | b.access[i];
        if a.access[i] == ACCESS_COMMON || b.access[i] == ACCESS_COMMON
            || (union & BUFFER_WRITES != 0 && !union.is_power_of_two())
        {
            a.sync[i] = SYNC_ALL;
            a.access[i] = ACCESS_COMMON;
        } else {
            a.access[i] = union;
        }
    }
    buffer_access_for(a, lazy).then_some(a)
}

fn valid_buffer_range(r: BufferRecord, len: u64) -> bool {
    r.offset < len && r.size != 0 && if r.size == u64::MAX { r.offset == 0 } else { r.size <= len - r.offset }
}

#[cfg(test)]
fn exclusive_buffer(r: BufferRecord) -> Result<std::sync::Arc<crate::shadow::Shadow>, Fallback> {
    exclusive_buffer_with(r, narrow_fed_barriers())
}

fn exclusive_buffer_with(r: BufferRecord, allow_grids: bool) -> Result<std::sync::Arc<crate::shadow::Shadow>, Fallback> {
    let object = r.resource as crate::object::This;
    if !r.resource.is_multiple_of(align_of::<usize>()) || !crate::resource::is_resource(object) {
        return Err(Fallback::Unknown);
    }
    let (ptr, len) = crate::resource::buffer_bytes(object).ok_or(Fallback::Unknown)?;
    let start = ptr as u64;
    let end = start.checked_add(len).ok_or(Fallback::Range)?;
    if !valid_buffer_range(r, len) {
        return Err(Fallback::Range);
    }
    use crate::resource::Creation;
    if !matches!(crate::resource::creation(object), Creation::Committed | Creation::Address | Creation::Heap) {
        return Err(Fallback::RebindCreation);
    }
    use crate::shadow::ExclusiveMiss;
    let copy = crate::shadow::existing_exclusive(start, end).map_err(|why| match why {
        ExclusiveMiss::Pieces => Fallback::Pieces,
        ExclusiveMiss::Missing => Fallback::Unknown,
        ExclusiveMiss::Overlapping => Fallback::RebindSpan,
    })?;
    // A mirror or window overlapping a take can miss the GPU's writes.
    // The taken copy itself still has to pass the backing checks below.
    if !copy.taken() && crate::regions::touches_taken(start as usize, len as usize) {
        return Err(Fallback::RebindTaken);
    }
    if crate::bufobj::meets(start as usize, len as usize) {
        return Err(Fallback::RebindBufobj);
    }
    let (base, bytes) = copy.span();
    if base > start || base.checked_add(bytes).is_none_or(|limit| end > limit) {
        return Err(Fallback::RebindSpan);
    }
    // NO_ACCESS deactivates the entire host resource, including any neighbours
    // or placed grid aliases.
    if r.access.contains(&ACCESS_NO_ACCESS)
        && (copy.has_grids() || r.offset != 0 || bytes != len || (r.size != u64::MAX && r.size != len))
    {
        return Err(Fallback::Scope);
    }
    // A fed heap can acquire a different placed buffer for an element grid
    // at any subsequent bind (Shadow::on_element).
    // Lines denotes the capability, even before the first alias exists.
    // Card staging and snapshots are separate allocations used around
    // submission. Only the card buffer is bound by title commands. Require
    // an exact mirror here rather than assuming ownership of neighbouring views.
    shadow_backing_with(&copy, start, len, allow_grids)?;
    Ok(copy)
}

fn shadow_backing_with(copy: &crate::shadow::Shadow, start: u64, len: u64, allow_grids: bool) -> Result<(), Fallback> {
    check_backing(copy.has_grids() && !allow_grids, copy.pieces_buffer(), copy.window(),
        copy.carded() && copy.span() != (start, len), copy.aliased_pool())?;
    slab_policy(copy.in_slab(), narrow_ownedslab())
}

fn shadow_backing(copy: &crate::shadow::Shadow, start: u64, len: u64) -> Result<(), Fallback> {
    shadow_backing_with(copy, start, len, false)
}

/// A constants copy may order just its source if the registry still names
/// that same exclusive backing. Call without the buffer registry lock.
pub(crate) fn narrow_shadow_uav(shadow: &crate::shadow::Shadow, address: u64, end: u64) -> bool {
    narrow_buffers() && eligible_shadow_uav(shadow, address, end)
}

pub(crate) fn eligible_shadow_uav(shadow: &crate::shadow::Shadow, address: u64, end: u64) -> bool {
    end > address
        && uav_backing(shadow_backing(shadow, address, end - address), shadow.uploaded())
        && crate::shadow::existing_exclusive(address, end).is_ok_and(|c| std::ptr::eq(c.as_ref(), shadow))
}

fn uav_backing(backing: Result<(), Fallback>, uploaded: bool) -> bool {
    backing.is_ok() && !uploaded
}

fn check_backing(grids: bool, pieces: bool, window: bool, carded: bool, pooled: bool) -> Result<(), Fallback> {
    if grids {
        Err(Fallback::Heapfeed)
    } else if pieces {
        Err(Fallback::Pieces)
    } else if window {
        Err(Fallback::RebindWindow)
    } else if carded {
        Err(Fallback::Carded)
    } else if pooled {
        Err(Fallback::Poolheap)
    } else {
        Ok(())
    }
}

fn validate_target(
    res: &ID3D12Resource,
    uploaded: bool,
    g: Global,
    targets: &crate::host::FastMap<usize, usize>,
    buffers: &[BufferBarrier],
    lazy: bool,
) -> Result<(), Fallback> {
    if !host_buffer_allows(res, g) {
        return Err(if uploaded { Fallback::RebindUploaded } else { Fallback::Scope });
    }
    if let Some(&slot) = targets.get(&(res.as_raw() as usize)) {
        let prior = &buffers[slot];
        let original = Global {
            sync: [prior.SyncBefore.0 as u32, prior.SyncAfter.0 as u32],
            access: [prior.AccessBefore.0 as u32, prior.AccessAfter.0 as u32],
        };
        if merge_scope_for(original, g, lazy).is_none() {
            return Err(Fallback::MergeConflict);
        }
    }
    Ok(())
}

fn upsert_target(
    list: &HostList,
    res: &ID3D12Resource,
    g: Global,
    targets: &mut crate::host::FastMap<usize, usize>,
    buffers: &mut Vec<BufferBarrier>,
) {
    match targets.entry(res.as_raw() as usize) {
        std::collections::hash_map::Entry::Occupied(slot) => {
            let prior = &mut buffers[*slot.get()];
            let original = Global {
                sync: [prior.SyncBefore.0 as u32, prior.SyncAfter.0 as u32],
                access: [prior.AccessBefore.0 as u32, prior.AccessAfter.0 as u32],
            };
            let merged = merge_scope_for(original, g, list.pending_barriers.is_lazy()).expect("validated before upsert");
            *prior = buffer_barrier(res, merged);
        }
        std::collections::hash_map::Entry::Vacant(slot) => {
            list.keep(res);
            slot.insert(buffers.len());
            buffers.push(buffer_barrier(res, g));
        }
    }
}

fn narrow_entry(list: &HostList, r: BufferRecord, targets: &mut crate::host::FastMap<usize, usize>,
    buffers: &mut Vec<BufferBarrier>) -> Result<(), Fallback> {
    narrow_entry_with(list, r, targets, buffers, narrow_buffers(), narrow_fed_barriers())
}

fn narrow_entry_with(
    list: &HostList,
    r: BufferRecord,
    targets: &mut crate::host::FastMap<usize, usize>,
    buffers: &mut Vec<BufferBarrier>,
    narrow: bool,
    allow_grids: bool,
) -> Result<(), Fallback> {
    if !narrow {
        return Err(Fallback::Disabled);
    }
    let lazy = list.pending_barriers.is_lazy();
    let mut g = buffer_scope_for(r, lazy)?;
    let copy = exclusive_buffer_with(r, allow_grids)?;
    normalize_indirect_reads(&mut g, copy.span().1 >= crate::indirect::PART_BYTES && crate::indirect::may_read_arguments());
    if list.compute_list {
        compute_scope(&mut g.sync);
    }
    if !buffer_access_for(g, lazy) {
        return Err(Fallback::Scope);
    }
    validate_target(&copy.buffer, copy.uploaded(), g, targets, buffers, lazy)?;
    // One visit for the check and for the entries: a buffer placed between
    // two visits would be entered with no check.
    let mut grids = smallvec::SmallVec::<[ID3D12Resource; 4]>::new();
    if allow_grids {
        copy.for_each_grid_buffer(|res| grids.push(res.clone()));
    }
    for res in &grids {
        validate_target(res, copy.uploaded(), g, targets, buffers, lazy)?;
    }
    upsert_target(list, &copy.buffer, g, targets, buffers);
    for res in &grids {
        upsert_target(list, res, g, targets, buffers);
    }
    Ok(())
}

// The candidate indices refer to the original globals, including intervening
// explicit globals and depth twins. Compact in order after the map locks drop.
fn prepare_buffers(list: &HostList, read: &mut Read) {
    if read.candidates.is_empty() {
        return;
    }
    let mut candidates = read.candidates.iter().peekable();
    let mut index = 0;
    read.kept.retain(|_| {
        let at = index;
        index += 1;
        let Some(&(_, r)) = candidates.next_if(|(i, _)| *i == at) else { return true };
        let result = narrow_entry(list, r, &mut read.targets, &mut read.buffers);
        #[cfg(feature = "diagnostics")]
        {
            stats::buffer(result.err(), 1);
            stats::add(stats::PASSED, u64::from(result.is_err()));
        }
        result.is_err()
    });
}

/// Elides same-layout pure-read texture barriers after [`HostList::stated_batch`]
/// has recorded layout tracking, preserving any texture that received a repair,
/// layout widening, zeroing/copying, or twin synchronization.
fn elide_rar_textures(read: &mut Read, covered: bool) {
    if !read.lazy || !covered || !read.tex_rar_eligible.iter().any(|&ok| ok) {
        return;
    }
    for &(at, _) in &read.repairs {
        if let Some(flag) = read.tex_rar_eligible.get_mut(at) {
            *flag = false;
        }
    }
    let need_remap = !read.repairs.is_empty() || !read.zeroed.is_empty() || !read.copied.is_empty();
    if need_remap {
        read.tex_remap.clear();
        read.tex_remap.resize(read.textures.len(), 0);
    }
    let mut write = 0usize;
    let mut removed = 0u32;
    for old in 0..read.textures.len() {
        let t = read.textures[old];
        let elide = read.tex_rar_eligible[old]
            && t.layout[0] == t.layout[1]
            && t.layout[0] != LAYOUT_UNDEFINED
            && t.flags == 0
            && !t.sync.contains(&SYNC_NONE)
            && !t.sync.contains(&SYNC_SPLIT)
            && is_pure_read_access(t.access[0])
            && is_pure_read_access(t.access[1]);
        if elide {
            removed += 1;
            continue;
        }
        if need_remap {
            read.tex_remap[old] = write;
        }
        read.textures[write] = t;
        write += 1;
    }
    if removed == 0 {
        return;
    }
    read.textures.truncate(write);
    #[cfg(feature = "diagnostics")]
    {
        read.rar += removed;
    }
    if need_remap {
        for (at, _) in &mut read.repairs {
            *at = read.tex_remap[*at];
        }
        for idx in read.zeroed.iter_mut().chain(&mut read.copied) {
            *idx = read.tex_remap[*idx];
        }
    }
}

/// The barriers in the title's `count` groups, for what a list has recorded
/// (`LARP_LIST_CUT`): a group that is not read ([`read`]) is one, as the full
/// barrier it becomes.
pub(crate) fn records_in(count: u32, groups: *const u8) -> u32 {
    if groups.is_null() || count > MOST_GROUPS {
        return count.min(1);
    }
    // SAFETY: as in `read`: the title passes `count` groups.
    let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    groups
        .iter()
        .map(|g| if g.records.is_null() || g.count > MOST_RECORDS { 1 } else { g.count.max(1) })
        .sum()
}

/// [`title_groups`] for a call of more barriers than a list that is cut (`LARP_LIST_CUT`) should
/// take at once, recorded in parts of `most` barriers. `next` gives the host list to record a part
/// of so many barriers on: a fresh one where the last is full.
///
/// First one full barrier. It orders and flushes at least what every global and buffer entry of
/// the call does (as [`Read::coalesce_globals`] has it), so these need no barrier of their own.
/// Then the texture entries ([`textures_in`]), whose layouts it does not change. What one call
/// gives and calls one after another would not is that all work before it is over before any of
/// its textures is taken into use, also in memory another of its entries lets go: the full
/// barrier keeps that for every part.
pub(crate) fn title_groups_in_parts<'a>(
    count: u32,
    groups: *const u8,
    most: u32,
    mut next: impl FnMut(u32) -> Option<&'a HostList>,
) {
    let Some(list) = next(1) else { return };
    sync_wait(list);
    for part in textures_in(count, groups).chunks(most.clamp(1, MOST_RECORDS) as usize) {
        let Some(list) = next(part.len() as u32) else { return };
        let group = Group { kind: GROUP_TEXTURE, count: part.len() as u32, records: part.as_ptr().cast() };
        title_groups(list, 1, std::ptr::from_ref(&group).cast());
    }
}

/// The texture entries of a title call, in its order, but first those that let a texture go (into
/// the undefined layout) that no entry before them names: its memory may be taken into use by
/// another entry, which must then not be recorded, and its zeros written, ahead of them.
fn textures_in(count: u32, groups: *const u8) -> Vec<TextureRecord> {
    if groups.is_null() || count > MOST_GROUPS {
        return Vec::new();
    }
    // SAFETY: as in `read`: the title passes `count` groups.
    let groups = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    let mut named = crate::host::FastSet::<usize>::default();
    let (mut first, mut rest) = (Vec::new(), Vec::new());
    for group in groups {
        if group.kind != GROUP_TEXTURE || group.records.is_null() || group.count == 0 || group.count > MOST_RECORDS {
            continue;
        }
        // SAFETY: as in `read`: the group holds `count` texture barriers.
        let records = unsafe { std::slice::from_raw_parts(group.records.cast::<TextureRecord>(), group.count as usize) };
        for r in records {
            let new = named.insert(r.resource);
            let to = if new && r.layout[1] == LAYOUT_UNDEFINED { &mut first } else { &mut rest };
            to.push(*r);
        }
    }
    first.append(&mut rest);
    first
}

/// A title call recorded as buffer barriers where exclusive, otherwise as globals (those
/// ordering execute-indirect widened for the clamp's read,
/// [`Read::normalize_globals`]) and its texture entries as texture barriers (nothing
/// when no entry is left), with the copies of depth textures' twins ahead
/// of and behind it ([`Read::twins`]). The list is told what the entries
/// say of each texture (`HostList::stated_batch`). Whether an entry orders
/// execute-indirect after it.
pub(crate) fn title_groups(list: &HostList, count: u32, groups: *const u8) -> bool {
    flush_non_lazy(list);
    thread_local! {
        static READ: std::cell::RefCell<Read> = Default::default();
    }
    READ.with_borrow_mut(|read| {
        read.direct = list.is_direct;
        read.compiler = list.pending_barriers.compiler;
        read.lazy = list.pending_barriers.is_lazy();
        let after_full = list.after_full_barrier.load(std::sync::atomic::Ordering::Relaxed);
        self::read_with_lazy(count, groups, read, after_full, list.pending_barriers.lazy.as_deref());
        prepare_buffers(list, read);
        read.normalize_globals();
        if list.compute_list {
            for g in &mut read.kept {
                compute_scope(&mut g.sync);
            }
            for texture in &mut read.textures {
                compute_scope(&mut texture.sync);
            }
        }
        read.coalesce_globals();
        #[cfg(feature = "diagnostics")]
        stated(list, read);
        list.stated_batch(&read.copies, &mut read.textures, &read.says, &mut read.repairs);
        // (Behind the line above: the list goes by what the title states.)
        for &i in &read.begun {
            wait_for_the_memory(&mut read.textures[i]);
        }
        elide_rar_textures(read, list.after_full_barrier.load(std::sync::atomic::Ordering::Relaxed));
        // Insert backwards so the original batch indices remain valid.
        for (at, bridge) in read.repairs.drain(..).rev() {
            read.textures.insert(at, bridge);
            for index in read.zeroed.iter_mut().chain(&mut read.copied) {
                if *index >= at {
                    *index += 1;
                }
            }
        }
        let empty = read.kept.is_empty() && read.buffers.is_empty() && read.textures.is_empty();
        #[cfg(feature = "diagnostics")]
        stats::elisions(read.rar, read.split_begins, empty);
        #[cfg(feature = "diagnostics")]
        list.note_op(|| {
            let recorded = if empty {
                "nothing recorded".to_owned()
            } else {
                format!(
                    "one Barrier call of {} global, {} buffer and {} texture barriers ({} twins given their depth textures, {} depth textures their twins)",
                    read.kept.len(),
                    read.buffers.len(),
                    read.textures.len(),
                    read.twins.iter().filter(|t| t.0).count(),
                    read.twins.iter().filter(|t| !t.0).count(),
                )
            };
            describe(count, groups, read, &recorded)
        });
        let has_twin_out = read.twins.iter().any(|t| !t.0);
        let has_twin_in = read.twins.iter().any(|t| t.0);
        if has_twin_out {
            flush_lazy(list);
            for (_, at, twin, sub) in read.twins.iter().filter(|t| !t.0) {
                list.twin_out(&read.copies[*at], twin, *sub);
            }
        }
        let after_full = if has_twin_out { false } else { after_full };
        let full = if let Some(lazy) = &list.pending_barriers.lazy {
            if !empty {
                if !read.zeroed.is_empty() || !read.copied.is_empty() {
                    flush_lazy(list);
                    if !read.kept.is_empty() || !read.buffers.is_empty() {
                        list.noted_barrier();
                    }
                    #[cfg(feature = "diagnostics")]
                    crate::passes::by(stats::SITE_TITLE);
                    zero_textures(list, read);
                    #[cfg(feature = "diagnostics")]
                    recorded(list, stats::SITE_TITLE);
                    mark_dirty(list, DIRTY_ALL);
                    false
                } else {
                    enqueue_lazy(list, lazy, read);
                    if has_twin_in {
                        flush_lazy(list);
                    }
                    let batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
                    if has_twin_in {
                        false
                    } else {
                        let has_non_subsumed_resources = !batch.textures.is_empty()
                            || batch.buffers.iter().any(|b| {
                                b.AccessBefore.0 as u32 == ACCESS_NO_ACCESS
                                    || b.AccessAfter.0 as u32 == ACCESS_NO_ACCESS
                            })
                            || (!batch.buffers.is_empty() && !after_full && batch.globals != [FULL]);
                        after_full_state(
                            after_full,
                            &batch.globals,
                            has_non_subsumed_resources,
                            read.twins.iter().map(|t| t.0),
                        )
                    }
                }
            } else {
                if has_twin_in {
                    flush_lazy(list);
                }
                after_full_state(
                    after_full,
                    &read.kept,
                    false,
                    read.twins.iter().map(|t| t.0),
                )
            }
        } else {
            if !empty {
                if !read.kept.is_empty() || !read.buffers.is_empty() {
                    list.noted_barrier();
                }
                #[cfg(feature = "diagnostics")]
                crate::passes::by(stats::SITE_TITLE);
                if read.zeroed.is_empty() && read.copied.is_empty() {
                    record_with_buffers(&list.list7, &read.kept, &read.buffers, &read.textures);
                } else {
                    zero_textures(list, read);
                }
                #[cfg(feature = "diagnostics")]
                recorded(list, stats::SITE_TITLE);
            }
            after_full_state(
                after_full,
                &read.kept,
                !read.textures.is_empty() || !read.buffers.is_empty(),
                read.twins.iter().map(|t| t.0),
            )
        };
        for (_, at, twin, sub) in read.twins.iter().filter(|t| t.0) {
            list.twin_in(&read.copies[*at], twin, *sub);
        }
        list.after_full_barrier.store(full, std::sync::atomic::Ordering::Relaxed);
        // (The list holds the textures from here: `HostList::stated_batch`.)
        read.textures.clear();
        read.clear_copies();
        read.twins.clear();
        read.orders_indirect
    })
}

/// Composes two consecutive texture barriers on the same resource and
/// subresource range (`A -> B` then `B -> C`) with no intervening GPU work
/// into a single `A -> C` barrier. Returns `None` on layout mismatch,
/// subresource mismatch, or invalid discard-without-UNDEFINED composition.
fn compose_texture(prev: &Texture, next: &Texture) -> Option<Texture> {
    if prev.resource != next.resource || prev.sub != next.sub {
        return None;
    }
    if prev.layout[1] != next.layout[0] || prev.layout[1] == LAYOUT_UNDEFINED {
        return None;
    }
    // D3D12_TEXTURE_BARRIER_FLAG_DISCARD requires LayoutBefore == UNDEFINED.
    if next.flags & 1 != 0 && prev.layout[0] != LAYOUT_UNDEFINED {
        return None;
    }
    // Never OR `next.sync[0]` into `prev.sync[0]` while keeping `prev.access[0]`:
    // that can synthesize incompatible `(SyncBefore, AccessBefore)` pairs
    // (e.g. SYNC_COPY with ACCESS_UNORDERED_ACCESS, Debug Layer id=1331).
    let covered = next.sync[0] == SYNC_NONE
        || prev.sync[0] == SYNC_ALL
        || (prev.sync[0] != SYNC_NONE && (next.sync[0] & !prev.sync[0]) == 0);
    if !covered {
        return None;
    }
    Some(Texture {
        sync: [prev.sync[0], next.sync[1]],
        access: [prev.access[0], next.access[1]],
        layout: [prev.layout[0], next.layout[1]],
        resource: prev.resource,
        sub: prev.sub,
        flags: prev.flags | next.flags,
    })
}

fn can_merge_textures(existing: &[Texture], incoming: &[Texture]) -> bool {
    let mut added = 0usize;
    for (idx, next) in incoming.iter().enumerate() {
        let mut prior = existing.iter().find(|prev| prev.resource == next.resource).copied();
        let mut matched = prior.is_some();
        for earlier in &incoming[..idx] {
            if earlier.resource == next.resource {
                prior = match prior {
                    Some(p) => {
                        let Some(composed) = compose_texture(&p, earlier) else { return false };
                        Some(composed)
                    }
                    None => Some(*earlier),
                };
                matched = true;
            }
        }
        if let Some(p) = prior {
            if compose_texture(&p, next).is_none() {
                return false;
            }
        } else if !matched {
            added += 1;
        }
    }
    existing.len() + added <= MOST_RECORDS as usize
}

fn merge_textures(existing: &mut Vec<Texture>, incoming: &mut Vec<Texture>) {
    for next in incoming.drain(..) {
        if let Some(prev) = existing.iter_mut().find(|prev| prev.resource == next.resource) {
            *prev = compose_texture(prev, &next).expect("checked composable before merge");
        } else {
            existing.push(next);
        }
    }
}

fn can_merge_buffers(existing: &[BufferBarrier], incoming: &[BufferBarrier]) -> bool {
    let mut added = 0usize;
    for (idx, next) in incoming.iter().enumerate() {
        let raw = next.pResource.as_ref().map(|r| r.as_raw());
        let next_g = Global {
            sync: [next.SyncBefore.0 as u32, next.SyncAfter.0 as u32],
            access: [next.AccessBefore.0 as u32, next.AccessAfter.0 as u32],
        };
        let mut prior = existing
            .iter()
            .find(|prev| prev.pResource.as_ref().map(|r| r.as_raw()) == raw)
            .map(|prev| Global {
                sync: [prev.SyncBefore.0 as u32, prev.SyncAfter.0 as u32],
                access: [prev.AccessBefore.0 as u32, prev.AccessAfter.0 as u32],
            });
        let mut matched = prior.is_some();
        for earlier in &incoming[..idx] {
            if earlier.pResource.as_ref().map(|r| r.as_raw()) == raw {
                let g = Global {
                    sync: [earlier.SyncBefore.0 as u32, earlier.SyncAfter.0 as u32],
                    access: [earlier.AccessBefore.0 as u32, earlier.AccessAfter.0 as u32],
                };
                prior = match prior {
                    Some(p) => {
                        let Some(merged) = merge_scope(p, g) else { return false };
                        Some(merged)
                    }
                    None => Some(g),
                };
                matched = true;
            }
        }
        if let Some(p) = prior {
            if merge_scope(p, next_g).is_none() {
                return false;
            }
        } else if !matched {
            added += 1;
        }
    }
    existing.len() + added <= MOST_RECORDS as usize
}

fn merge_buffers(existing: &mut Vec<BufferBarrier>, incoming: &mut Vec<BufferBarrier>) {
    use windows::Win32::Graphics::Direct3D12::{D3D12_BARRIER_ACCESS, D3D12_BARRIER_SYNC};
    for next in incoming.drain(..) {
        let raw = next.pResource.as_ref().map(|r| r.as_raw());
        if let Some(prev) = existing.iter_mut().find(|prev| prev.pResource.as_ref().map(|r| r.as_raw()) == raw) {
            let a = Global {
                sync: [prev.SyncBefore.0 as u32, prev.SyncAfter.0 as u32],
                access: [prev.AccessBefore.0 as u32, prev.AccessAfter.0 as u32],
            };
            let b = Global {
                sync: [next.SyncBefore.0 as u32, next.SyncAfter.0 as u32],
                access: [next.AccessBefore.0 as u32, next.AccessAfter.0 as u32],
            };
            let merged = merge_scope(a, b).expect("checked mergeable before merge");
            prev.SyncBefore = D3D12_BARRIER_SYNC(merged.sync[0] as i32);
            prev.SyncAfter = D3D12_BARRIER_SYNC(merged.sync[1] as i32);
            prev.AccessBefore = D3D12_BARRIER_ACCESS(merged.access[0] as i32);
            prev.AccessAfter = D3D12_BARRIER_ACCESS(merged.access[1] as i32);
        } else {
            existing.push(next);
        }
    }
}

/// Appends normalized barriers from `read` into `lazy`, composing compatible
/// duplicate texture transitions (`A -> B` then `B -> C`) and mergeable buffer
/// barriers in place. Flushes the existing queue first only on incompatible
/// layout/subresource/scope conflicts or when `MOST_RECORDS` would be exceeded.
///
/// The queued entries end the list's repeated reads here, as recorded ones
/// do ([`HostList::noted_barrier`]): the next bind asks for them
/// ([`HostList::read_key`]) before the draw behind it records the queue.
fn enqueue_lazy(list: &HostList, lazy: &LazyQueue, read: &mut Read) {
    use std::sync::atomic::Ordering::Relaxed;
    if !read.kept.is_empty() || !read.buffers.is_empty() {
        list.invalidate_reads();
    }
    let needs_flush = if lazy.non_empty.load(Relaxed) {
        let batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
        !can_merge_textures(&batch.textures, &read.textures)
            || !can_merge_buffers(&batch.buffers, &read.buffers)
    } else {
        false
    };
    if needs_flush {
        emit_lazy(list, lazy);
    }
    let mut batch = lazy.queue.lock().unwrap_or_else(|e| e.into_inner());
    batch.globals.extend_from_slice(&read.kept);
    coalesce_globals_vec(&mut batch.globals);
    if !read.buffers.is_empty() {
        batch.has_title_buffer = true;
    }
    if batch.buffers.is_empty() {
        batch.buffers.append(&mut read.buffers);
    } else {
        merge_buffers(&mut batch.buffers, &mut read.buffers);
    }
    if batch.textures.is_empty() {
        batch.textures.append(&mut read.textures);
    } else {
        merge_textures(&mut batch.textures, &mut read.textures);
    }
    if !batch.globals.is_empty() || !batch.buffers.is_empty() || !batch.textures.is_empty() {
        lazy.non_empty.store(true, Relaxed);
    }
}

const SYNC_RENDER_TARGET: u32 = 0x40;
const ACCESS_RENDER_TARGET: u32 = 0x8;

/// What becomes of a texture in the alias pool's heap
/// (`crate::poolheap::pooled`) at a title entry that takes it into use out
/// of the undefined layout ([`taken`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Taken {
    /// Given zeros, by a clear of it as a render target.
    Cleared,
    /// Given zeros, by a copy: one that shaders write and that is no render
    /// target.
    Copied,
    // Left as it is, holding what shares its memory, and counted
    // ([`note_taken`]).
    /// Discarded into a layout only draws, clears, copies or resolves
    /// write it in.
    Written,
    /// With no discard flag.
    Kept,
    /// Of several samples.
    Samples,
    /// A depth texture, a render target of a typeless format (no view of it
    /// clears it, and D3D12 takes only a copy of a whole subresource as a
    /// target's initialisation, not [`copy_zeros`]' parts), or one that
    /// neither draws nor shaders write.
    Other,
}

/// What becomes of a pooled texture of resource flags `made`, `format` and
/// `samples` at a title entry of `layout` (before and after) and `flags`;
/// `None` where the entry does not take it into use.
///
/// The title discards textures straight into a layout its shaders read,
/// or read and write, and then reads texels it has not written (the Series
/// S profile's focus view samples two 1920x1080 targets so every frame; its
/// water reads a target a compute shader wrote part of): the console's
/// discard of a compressed target leaves its metadata saying cleared, and
/// the reads give zero. The host's discard leaves the memory as it is, here
/// other members' last writes: the focus view drew them as green and yellow
/// blocks, the water as fringes. A texture of memory of its own came out
/// right only because nothing else wrote that memory. So such a texture is
/// given zeros on the host instead.
fn taken(
    layout: [u32; 2],
    flags: u32,
    made: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
    format: u32,
    samples: u32,
) -> Option<Taken> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS};
    if layout[0] != LAYOUT_UNDEFINED || layout[1] == LAYOUT_UNDEFINED {
        return None;
    }
    let unordered = matches!(layout[1], LAYOUT_UNORDERED_ACCESS | LAYOUT_DIRECT_UNORDERED_ACCESS);
    let target = made.contains(D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET);
    Some(if flags & 1 == 0 {
        Taken::Kept
    } else if written_layout(layout[1]) && !unordered {
        Taken::Written
    } else if samples > 1 {
        Taken::Samples
    } else if zeroed_by_clear(target, format, samples) {
        Taken::Cleared
    } else if !target && made.contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) {
        Taken::Copied
    } else {
        Taken::Other
    })
}

/// Counts what became of pooled textures taken into use, and says the
/// counts once, some way into play: what is left as it is then names what a
/// picture still wrong with the pool shared may come from. Once the line is
/// said nothing is counted: a load, and no write to the shared counters.
fn note_taken(taken: Taken) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    /// A few hundred a frame: about half a minute.
    const SAID_AT: u64 = 1 << 17;
    static SEEN: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
    static ALL: AtomicU64 = AtomicU64::new(0);
    if ALL.load(Relaxed) >= SAID_AT {
        return;
    }
    SEEN[taken as usize].fetch_add(1, Relaxed);
    if ALL.fetch_add(1, Relaxed) + 1 == SAID_AT {
        let n = |taken: Taken| SEEN[taken as usize].load(Relaxed);
        tracing::info!(
            "alias pool: of the first {SAID_AT} times the title took a texture that shares memory into use, {} were given \
             zeros by a clear and {} by a copy; left holding what shares their memory: {} discarded to be drawn, cleared or \
             copied into, {} with no discard, {} of several samples, {} depth textures, typeless targets and others (said once)",
            n(Taken::Cleared),
            n(Taken::Copied),
            n(Taken::Written),
            n(Taken::Kept),
            n(Taken::Samples),
            n(Taken::Other),
        );
    }
}

/// A pooled texture taken into use with what shares its memory still in it,
/// as [`note_left`] names it: two of one shape and use are the same one, as
/// the title lays its pool out anew each time its picture's size changes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Left {
    /// Width, height, and slices or depth.
    size: [u32; 3],
    mips: u32,
    samples: u32,
    /// The host texture's format and resource flags, by D3D12's numbers.
    format: u32,
    made: u32,
    taken: Taken,
    /// Its first use: the layout it is taken into, and the stages.
    layout: u32,
    sync: u32,
}

/// The most different textures [`note_left`] names.
const LEFT_NAMED: usize = 64;

/// Adds `left` to those `named`: whether it is a new one, and there is room.
fn left_new(named: &mut Vec<Left>, left: Left) -> bool {
    let new = named.len() < LEFT_NAMED && !named.contains(&left);
    if new {
        named.push(left);
    }
    new
}

/// Names, at the debug level, the first [`LEFT_NAMED`] different textures
/// that [`note_taken`] counts as left as they are: old texels in a picture
/// are then looked for in these. With the level off, or all of them named,
/// it costs a load; else a search of a short list, about 30 times a frame.
fn note_left(left: impl FnOnce() -> Left) {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    static ALL: AtomicBool = AtomicBool::new(false);
    static NAMED: std::sync::Mutex<Vec<Left>> = std::sync::Mutex::new(Vec::new());
    if ALL.load(Relaxed) || !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }
    let left = left();
    let mut named = NAMED.lock().unwrap_or_else(|e| e.into_inner());
    if !left_new(&mut named, left) {
        return;
    }
    ALL.store(named.len() == LEFT_NAMED, Relaxed);
    let number = named.len();
    drop(named);
    let Left { size: [width, height, slices], mips, samples, format, made, taken, layout, sync } = left;
    tracing::debug!(
        "alias pool: left holding what shares its memory, {number} of at most {LEFT_NAMED}: {width}x{height}x{slices}, \
         {mips} mips, {samples} samples, format {format}, flags {made:#x}, {taken:?}, first used in layout {layout} by \
         stages {sync:#x}"
    );
}

/// A typeless format (`DXGI_FORMAT_*_TYPELESS`), in which neither a render
/// target view nor a shader resource view can be made.
pub(crate) fn typeless(format: u32) -> bool {
    matches!(format, 1 | 5 | 9 | 15 | 19 | 23 | 27 | 33 | 39 | 44 | 48 | 53 | 60 | 70 | 73 | 76 | 79 | 82 | 90 | 92 | 94 | 97)
}

/// Whether a pooled texture of host `format` and `samples`, made as a render
/// target or not (`target`), is given its zeros by a clear in its own format
/// ([`Taken::Cleared`], [`clear_range`]): the one rule for the route
/// ([`taken`]), for the textures made to take it ([`clearable_with`]) and for
/// the clear value they are made with (`crate::resource::pool_clear_value`).
pub(crate) fn zeroed_by_clear(target: bool, format: u32, samples: u32) -> bool {
    target && samples == 1 && !typeless(format)
}

/// Whether a pooled texture of host resource `flags` (the title's `0x1`
/// render target, `0x2` depth, `0x4` unordered access), host `format` and
/// `samples` is made with the render target flag added, so that
/// [`taken`] gives it zeros by a clear ([`Taken::Cleared`]) and not by a copy
/// of zeros ([`Taken::Copied`]): it has unordered access and no render
/// target or depth flag, one sample, a format that is not typeless (a view
/// of it as a render target needs its own format), and `renders` says the
/// host can render to the format.
///
/// A 3D texture qualifies: [`clear_range`] clears it through a view of all
/// its depth slices, one mip at a time.
fn clearable_with(flags: u32, format: u32, samples: u32, renders: impl Fn(u32) -> bool) -> bool {
    const TARGET: u32 = 1;
    const DEPTH: u32 = 2;
    const UNORDERED: u32 = 4;
    flags & UNORDERED != 0 && flags & (TARGET | DEPTH) == 0 && zeroed_by_clear(true, format, samples) && renders(format)
}

/// [`clearable_with`] for the host in use: false while there is none.
pub(crate) fn clearable(flags: u32, format: u32, samples: u32) -> bool {
    clearable_with(flags, format, samples, renders_to)
}

/// Whether the host can render to `format` (`D3D12_FORMAT_SUPPORT1_RENDER_TARGET`),
/// asked once a format. False while there is no host device, and for a
/// format number the table does not hold.
fn renders_to(format: u32) -> bool {
    use windows::Win32::Graphics::Direct3D12::D3D12_FORMAT_SUPPORT1_RENDER_TARGET;
    format < 256 && crate::host::host()
        .and_then(|host| host.format_support(format))
        .is_some_and(|flags| flags.0 & D3D12_FORMAT_SUPPORT1_RENDER_TARGET.0 != 0)
}

/// The batches [`zero_textures`] records: the call's entries with each
/// picked entry (one per resource and subresource range) sent to
/// RENDER_TARGET in place, the clears' entries, and the transitions back.
///
/// A picked entry's own later entries in the same call naming the same
/// resource and range are dropped from the first batch: the resource is
/// in RENDER_TARGET then, not in the layout the picked entry named, so
/// recording them there would transition it out of RENDER_TARGET before
/// the clear (and from a layout it is not in). They collapse into the
/// picked entry: cleared once in RENDER_TARGET, then restored straight
/// to the last such entry's layout — the layout the title's chain ends
/// in.
///
/// An entry of the same resource, earlier or later, whose range overlaps
/// the picked entry's without being equal to it leaves the batch as the
/// title stated, with no clear ([`ranges_overlap`]): recording it against
/// the resource the clear has put in RENDER_TARGET would name a state it
/// is no longer in, and its own after layout could move the overlapping
/// part out of RENDER_TARGET before the clear. The check is symmetric, so
/// when both overlapping entries are picked neither is injected and the
/// whole conflicting set stands as the title stated it.
fn zeroed_batch(textures: &[Texture], zeroed: &[usize], scratch: &mut BatchScratch) {
    scratch.split(textures.len(), zeroed.len());
    for &i in zeroed {
        let t = textures[i];
        if scratch.cleared.iter().any(|&c| textures[c].resource == t.resource && textures[c].sub == t.sub) {
            continue;
        }
        // Where the chain ends is where the restore lands.
        let Some(last) = chain_end(textures, i) else { continue };
        scratch.cleared.push(i);
        let fin = textures[last];
        scratch.then.push(Texture {
            sync: [SYNC_RENDER_TARGET, fin.sync[1]],
            access: [ACCESS_RENDER_TARGET, fin.access[1]],
            layout: [LAYOUT_RENDER_TARGET, fin.layout[1]],
            resource: t.resource,
            sub: t.sub,
            flags: 0,
        });
        for j in i + 1..=last {
            if textures[j].resource == t.resource && textures[j].sub == t.sub {
                scratch.dropped[j] = true;
            }
        }
    }
    for (idx, t) in textures.iter().enumerate() {
        if scratch.dropped[idx] {
            continue;
        }
        let mut e = *t;
        if scratch.cleared.contains(&idx) {
            e.layout[1] = LAYOUT_RENDER_TARGET;
            e.access[1] = ACCESS_RENDER_TARGET;
            e.sync[1] = SYNC_RENDER_TARGET;
        }
        scratch.first.push(e);
    }
}

/// [`zeroed_batch`]'s working storage, kept per thread across calls
/// ([`BatchScratch`]): each call clears what the last left and reuses the
/// capacity, so no call allocates.
struct BatchScratch {
    cleared: Vec<usize>,
    dropped: Vec<bool>,
    then: Vec<Texture>,
    first: Vec<Texture>,
}

impl BatchScratch {
    fn new() -> Self {
        BatchScratch { cleared: Vec::new(), dropped: Vec::new(), then: Vec::new(), first: Vec::new() }
    }

    /// Clears the buffers and sizes them for this call: `dropped` one flag
    /// per entry, `then` room for the `zeroed` picks, `cleared` and `first`
    /// empty. [`zeroed_batch`] fills them through `scratch`.
    fn split(&mut self, textures: usize, zeroed: usize) {
        self.cleared.clear();
        self.dropped.clear();
        self.dropped.resize(textures, false);
        self.then.clear();
        self.then.reserve(zeroed);
        self.first.clear();
        self.first.reserve(textures);
    }
}

/// The last of the call's entries of picked entry `i`'s resource and range:
/// its layout is the one the title's chain ends in, so the one zeros given
/// at `i` must leave the texture in. `None` where the texture is given none
/// and the entries stand as the title stated them: another entry's range
/// overlaps the picked one without being equal to it ([`zeroed_batch`]), or
/// the chain ends in the undefined layout. There the call has let the
/// texture go, and may have taken another that shares its memory into use:
/// zeros written behind the call would land in that one.
fn chain_end(textures: &[Texture], i: usize) -> Option<usize> {
    let t = textures[i];
    let of = |e: &Texture| e.resource == t.resource;
    if textures.iter().any(|e| of(e) && e.sub != t.sub && ranges_overlap(t.sub, e.sub)) {
        return None;
    }
    let last = textures.iter().rposition(|e| of(e) && e.sub == t.sub)?;
    (textures[last].layout[1] != LAYOUT_UNDEFINED).then_some(last)
}

/// The barriers around the copies of zeros into the entries `copied`,
/// recorded behind the title's own batch: out of the layout that batch
/// leaves each texture in ([`chain_end`]) to where a copy writes it, and
/// back, one pair per resource and range. The title's entry stands as it
/// is, so its discard has made the texture's metadata valid before copies
/// that each write a part of it ([`zero_boxes`]). The first waits for
/// everything: what used the memory last may be any member of the pool.
/// The before-copy vector is cleared and the restore vector is appended to, so
/// the caller can reuse its per-thread scratch buffers.
fn copied_batch(
    textures: &[Texture],
    copied: &[usize],
    there: &mut Vec<Texture>,
    back: &mut Vec<Texture>,
) {
    there.clear();
    for &i in copied {
        let Some(last) = chain_end(textures, i) else { continue };
        let t = textures[last];
        if there.iter().any(|e| e.resource == t.resource && e.sub == t.sub) {
            continue;
        }
        there.push(Texture {
            sync: [SYNC_ALL, SYNC_COPY],
            access: [t.access[1], ACCESS_COPY_DEST],
            layout: [t.layout[1], LAYOUT_COPY_DEST],
            flags: 0,
            ..t
        });
        back.push(Texture {
            sync: [SYNC_COPY, t.sync[1]],
            access: [ACCESS_COPY_DEST, t.access[1]],
            layout: [LAYOUT_COPY_DEST, t.layout[1]],
            flags: 0,
            ..t
        });
    }
}

/// Whether what begins in the memory the alias pool's members share waits
/// for what had it (`LARP_ALIAS_WAITS`, on unless switched off).
fn alias_waits() -> bool {
    static ON: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| larp_core::switch::asked("LARP_ALIAS_WAITS").unwrap_or(true));
    *ON
}

/// Whether the title's buffer `resource` lies in the alias pool while the
/// pool's members share memory (`crate::poolheap`). Asked only for an entry
/// with SYNC_NONE on a side ([`memory_wait`]).
fn shares_memory(resource: usize) -> bool {
    #[cfg(test)]
    if let Some(shared) = SHARES_MEMORY.get() {
        return shared == resource;
    }
    let object = resource as crate::object::This;
    crate::cardmem::share_pool()
        && resource.is_multiple_of(align_of::<usize>())
        && crate::resource::is_resource(object)
        && crate::resource::buffer_bytes(object)
            .is_some_and(|(at, _)| crate::regions::pool_range_of(at as usize).is_some())
}

#[cfg(test)]
thread_local! {
    /// The one buffer [`shares_memory`] is true of, for tests with no pool.
    static SHARES_MEMORY: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// The global barrier that stands for a buffer entry with SYNC_NONE on one
/// side, where the buffer shares its memory ([`shares_memory`]). NONE says
/// that nothing used the buffer before, or uses it after; other members of
/// the pool do use its memory, and Direct3D orders them only by a barrier.
/// A buffer that begins waits for everything ahead of it: the memory may
/// have been any member's. One that ends hands on what was written to it; a
/// read leaves nothing to hand on, and what begins there waits for it.
/// `None` for an entry with no such side, and one that needs no wait.
fn memory_wait(g: Global) -> Option<Global> {
    // Half of a split barrier: a global one has no halves.
    let whole = |i: usize| if g.sync[i] == SYNC_SPLIT { (SYNC_ALL, ACCESS_COMMON) } else { (g.sync[i], g.access[i]) };
    match g.sync {
        [SYNC_NONE, SYNC_NONE] => None,
        [SYNC_NONE, _] => Some(Global { sync: [SYNC_ALL, whole(1).0], access: [ACCESS_COMMON; 2] }),
        [_, SYNC_NONE] => {
            let (sync, access) = whole(0);
            (access == ACCESS_COMMON || access & BUFFER_WRITES != 0)
                .then_some(Global { sync: [sync, SYNC_ALL], access: [access, ACCESS_COMMON] })
        }
        _ => None,
    }
}

/// An entry that takes a pooled texture into use and waits for nothing (the
/// title waits for the memory's last use elsewhere, or not at all) waits for
/// everything ahead of it: neither its first writes nor the zeros it is
/// given ([`zero_textures`]) may run before the member that had the memory
/// is done with it.
fn wait_for_the_memory(entry: &mut Texture) {
    if entry.sync[0] == SYNC_NONE {
        entry.sync[0] = SYNC_ALL;
    }
}

/// Whether two entries' subresource ranges of one resource can name a
/// subresource in common: the whole range meets every range; the single
/// form names one index and ignores the rest of its array
/// ([`subresource_in_range`]), so two singles meet when their indices are
/// equal; a single index cannot be placed against a range of mips and
/// slices without the texture's mip count, so it is always taken to meet
/// it; two ranges meet where their mip spans and slice spans cross.
/// Planes are not told apart (a clear takes plane 0 of each mip and slice
/// it names), so ranges differing only in planes are taken to meet.
fn ranges_overlap(a: [u32; 6], b: [u32; 6]) -> bool {
    if a == b {
        return true;
    }
    if a[0] == ALL_SUBRESOURCES || b[0] == ALL_SUBRESOURCES {
        return true;
    }
    let a_single = a[1] == 0;
    let b_single = b[1] == 0;
    if a_single && b_single {
        return a[0] == b[0];
    }
    if a_single || b_single {
        return true;
    }
    a[0] < b[0].saturating_add(b[1])
        && b[0] < a[0].saturating_add(a[1])
        && a[2] < b[2].saturating_add(b[3].max(1))
        && b[2] < a[2].saturating_add(a[3].max(1))
}

/// Records the call's barriers with the entries to clear ([`taken`]) sent to
/// RENDER_TARGET, clears what those name to zero, and takes them on to the
/// layout the title named (see [`zeroed_batch`] for a resource the call
/// names again after a picked entry); and behind them copies zeros into the
/// textures that cannot be cleared so ([`copied_batch`]). The clears' view slots are reserved
/// before any barrier is recorded: when they cannot be, the title's own
/// batch is recorded with nothing cleared and nothing restored, never a
/// transition through RENDER_TARGET as though the clear had happened
/// ([`zero_plan`]).
fn zero_textures(list: &HostList, read: &mut Read) {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    // One-time notices. Each flag is read before it is taken, so once set the
    // steady path only reads the flag — no shared cache-line write per call —
    // and the first event takes it, so each line is said exactly once.
    static SAID: AtomicBool = AtomicBool::new(false);
    static SKIPPED: AtomicBool = AtomicBool::new(false);
    for &i in read.zeroed.iter().chain(&read.copied) {
        wait_for_the_memory(&mut read.textures[i]);
    }
    // The most one clear of the picked entries takes, from each one's
    // texture: one reservation of this thread's view heap covers every
    // clear of the call ([`reserve_views`], [`clear_range`]).
    let needed = cleared_slots(read.zeroed.iter().filter_map(|&i| {
        let t = &read.textures[i];
        // SAFETY: the texture is borrowed from `read.copies`, live for the call.
        let texture = unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }?;
        // SAFETY: a plain query on a live resource.
        let desc = unsafe { texture.GetDesc() };
        Some(clear_view_ranges(&desc, t.sub))
    }));
    // The batches live in this thread's scratch across calls. After the
    // largest call has warmed it, clears and copied-zero barriers reuse
    // their capacity.
    SCRATCH.with(|scratch| {
        let mut scratch = scratch.borrow_mut();
        let scratch = scratch.get_or_insert_with(BatchScratch::new);
        let planned = zero_plan(&read.textures, &read.zeroed, needed, reserve_views, scratch);
        // Said once, and the flag is only read on the steady path: once it
        // is set, no write touches the shared cache line per call.
        if planned.is_none() && !SKIPPED.load(Relaxed) {
            SKIPPED.store(true, Relaxed);
            tracing::warn!("alias pool: render target clears skipped, the view heap could not be grown (said once)");
        }
        // A failed plan leaves the title's own batch standing (nothing
        // cleared, nothing restored): `read.textures` is recorded as it is,
        // no clone. A planned one records the scratch's rewritten entries.
        let first: &[Texture] = if planned.is_some() { &scratch.first } else { &read.textures };
        record_with_buffers(&list.list7, &read.kept, &read.buffers, first);
        for &i in &scratch.cleared {
            let t = &read.textures[i];
            // SAFETY: the texture is borrowed from `read.copies`, live for the call.
            let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }) else { continue };
            clear_range(&list.list7, texture, t.sub);
        }
        // (Behind the title's batch and the clears, whose textures are others.)
        if !read.copied.is_empty()
            && let Some(zeros) = zero_texels()
        {
            copied_batch(&read.textures, &read.copied, &mut scratch.first, &mut scratch.then);
            if !scratch.first.is_empty() {
                record(&list.list7, &[], &scratch.first);
                for t in &scratch.first {
                    // SAFETY: as above.
                    let Some(texture) = (unsafe { ID3D12Resource::from_raw_borrowed(&t.resource) }) else { continue };
                    copy_zeros(&list.list7, texture, t.sub, zeros);
                }
            }
        }
        if !scratch.then.is_empty() {
            record(&list.list7, &[], &scratch.then);
        }
        // Said once, and only when a clear was really recorded: a plan
        // with nothing picked (every candidate rejected) clears nothing.
        // The flag is only read on the steady path: once set, no write
        // touches the shared cache line per call.
        if !scratch.cleared.is_empty() && !SAID.load(Relaxed) {
            SAID.store(true, Relaxed);
            tracing::info!(
                "alias pool: a render target the title takes into use for its shaders with discard is cleared to zero, as the \
                 console's discard leaves it (said once)"
            );
        }
    });
}

// This thread's scratch for zeroed and copied barrier batches, kept across
// calls and grown to the largest call; after warm-up, the recording path
// reuses those capacities.
thread_local! {
    static SCRATCH: std::cell::RefCell<Option<BatchScratch>> = const { std::cell::RefCell::new(None) };
}

/// The bytes of [`zero_texels`].
const ZERO_TEXELS: u64 = 8 << 20;

/// [`ZERO_TEXELS`] bytes of zeros in the card's memory, the source of
/// [`copy_zeros`]: a committed buffer as the system made it, which nothing
/// writes. Kept for the run after the first successful allocation. A
/// failed allocation can be retried in a later frame.
fn zero_texels() -> Option<&'static ID3D12Resource> {
    static ZEROS: std::sync::OnceLock<ID3D12Resource> = std::sync::OnceLock::new();
    static FAILED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    zero_texels_with(&ZEROS, &FAILED, crate::frame::current, || {
        let zeros = crate::host::host()?.uav_buffer(crate::hostmem::Pool::Copies, ZERO_TEXELS)?;
        crate::host::name(&zeros, || "zeros for the alias pool's textures".to_owned());
        Some(zeros)
    })
}

fn zero_texels_with<'a, T>(
    zeros: &'a std::sync::OnceLock<T>,
    failed: &std::sync::atomic::AtomicU64,
    frame: impl FnMut() -> u64,
    make: impl FnOnce() -> Option<T>,
) -> Option<&'a T> {
    crate::shadow::kept_once(zeros, failed, frame, make)
}

/// The boxes `[y, z, height, depth]` in which a subresource of `height`
/// rows of `pitch` bytes and `depth` slices is filled from a buffer of
/// [`ZERO_TEXELS`] bytes: whole slices, as many as it holds, or rows of one
/// slice. (A 3840x2160 texture of 8 bytes a texel is 63 MB: a buffer as
/// large would take memory from the card the pool is shared to save.)
fn zero_boxes(height: u32, depth: u32, pitch: u32) -> impl Iterator<Item = [u32; 4]> {
    let slice = u64::from(height) * u64::from(pitch);
    let (rows, slices) = if slice <= ZERO_TEXELS {
        (height, ZERO_TEXELS / slice.max(1))
    } else {
        ((ZERO_TEXELS / u64::from(pitch)) as u32, 1)
    };
    (0..depth)
        .step_by(slices as usize)
        .flat_map(move |z| (0..height).step_by(rows as usize).map(move |y| [y, z, rows.min(height - y), depth.min(z + slices as u32) - z]))
}

/// Copies zeros from `zeros` ([`zero_texels`]) into subresource range `sub`
/// (a [`Texture::sub`]) of colour texture `texture`, in COPY_DEST.
fn copy_zeros(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource, sub: [u32; 6], zeros: &ID3D12Resource) {
    use windows::Win32::Graphics::Direct3D12::*;
    let Some(host) = crate::host::host() else { return };
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { texture.GetDesc() };
    let mips = u32::from(desc.MipLevels).max(1);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize).max(1) };
    let (mip_range, slice_range) = clear_ranges(mips, slices, sub);
    for index in slice_range.flat_map(|slice| mip_range.clone().map(move |mip| mip + slice * mips)) {
        let mut whole = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        // SAFETY: a plain query of the device for one subresource.
        unsafe { host.device.GetCopyableFootprints(&desc, index, 1, 0, Some(&mut whole), None, None, None) };
        let to = D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(texture) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: index },
        };
        for [y, z, height, depth] in zero_boxes(whole.Footprint.Height, whole.Footprint.Depth, whole.Footprint.RowPitch) {
            let from = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: as above.
                pResource: unsafe { std::mem::transmute_copy(zeros) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Height: height, Depth: depth, ..whole.Footprint },
                    },
                },
            };
            // SAFETY: an open list, a live texture the list holds
            // (`HostList::stated_batch`) and a buffer that is never let go.
            unsafe { list.CopyTextureRegion(&to, 0, y, z, &from, None) };
        }
    }
}

/// The batches [`zero_textures`] records: [`zeroed_batch`] of the call's
/// entries when the clears' `needed` view slots can be reserved, or `None`
/// when they cannot — then the title's own batch is recorded with nothing
/// cleared and nothing restored, never a transition through RENDER_TARGET
/// as though the clear had happened. Nothing to reserve (`needed` zero):
/// the injection stands without a reservation. The batches live in
/// `scratch`, reused across calls.
fn zero_plan(
    textures: &[Texture],
    zeroed: &[usize],
    needed: usize,
    reserve: impl FnOnce(usize) -> Result<(), ()>,
    scratch: &mut BatchScratch,
) -> Option<()> {
    if needed > 0 && reserve(needed).is_err() {
        // The caller records the title's own batch; the scratch's buffers
        // must not carry the last call's clears or restores into it.
        scratch.cleared.clear();
        scratch.then.clear();
        scratch.first.clear();
        return None;
    }
    zeroed_batch(textures, zeroed, scratch);
    Some(())
}

/// Count depth slices as part of a 3D mip, never as array slices.
fn clear_view_ranges(desc: &D3D12_RESOURCE_DESC, sub: [u32; 6]) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let mips = u32::from(desc.MipLevels).max(1);
    let slices = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize).max(1) };
    clear_ranges(mips, slices, sub)
}

/// Each view covers the whole selected slice range of one mip. Slots can
/// be reused between clears, so reserve for the largest range in the batch.
fn cleared_slots(ranges: impl IntoIterator<Item = (std::ops::Range<u32>, std::ops::Range<u32>)>) -> usize {
    let mut needed = 0;
    for (mip_range, slice_range) in ranges {
        needed = needed.max(if slice_range.is_empty() { 0 } else { mip_range.len() });
    }
    needed
}

struct RtvViews {
    // Keeps every handle based on `start` live until this heap is replaced.
    _heap: ID3D12DescriptorHeap,
    capacity: u32,
    start: usize,
    step: usize,
}

/// Grows this thread's render target view heap to `capacity` slots, as the
/// clears of a call take them ([`RTV_VIEWS`], [`clear_range`]). Fails when
/// the host has no device or the heap cannot be made.
fn reserve_views(capacity: usize) -> Result<(), ()> {
    use windows::Win32::Graphics::Direct3D12::*;
    let Some(host) = crate::host::host() else { return Err(()) };
    RTV_VIEWS.with(|views| {
        let mut views = views.borrow_mut();
        let capacity = u32::try_from(capacity).map_err(|_| ())?.max(16);
        if views.as_ref().is_none_or(|held| held.capacity < capacity) {
            // SAFETY: a plain creation on our device.
            let made = unsafe {
                host.device.CreateDescriptorHeap::<ID3D12DescriptorHeap>(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                    NumDescriptors: capacity,
                    ..Default::default()
                })
            };
            let Ok(made) = made else { return Err(()) };
            // SAFETY: the new RTV heap and its creating device are live.
            let (start, step) = unsafe {
                (
                    made.GetCPUDescriptorHandleForHeapStart().ptr,
                    host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV),
                )
            };
            *views = Some(RtvViews { _heap: made, capacity, start, step: step as usize });
        }
        Ok(())
    })
}

// This thread's render target view heap for the clears of a call
// ([`clear_range`]), grown to the most a call has needed
// ([`reserve_views`]). (A clear's view is read when the clear is
// recorded, as for every non-shader-visible view, so the slots are free
// again once the call returns.)
thread_local! {
    static RTV_VIEWS: std::cell::RefCell<Option<RtvViews>> = const { std::cell::RefCell::new(None) };
}

/// The kind of render target view a clear's view of a texture takes:
/// every texture dimension the allocator places a render target in (its
/// `d3d12ma` resource classes) has one, so no pooled target's clear is
/// silently skipped. `array`: more than one array slice.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RtvKind {
    Texture1D,
    Texture1DArray,
    Texture2D,
    Texture2DArray,
    Texture3D,
}

/// The [`RtvKind`] of a texture of `dimension`, which has more than one
/// array slice: none for a buffer, which is no render target.
fn rtv_kind(dimension: D3D12_RESOURCE_DIMENSION, array: bool) -> Option<RtvKind> {
    use windows::Win32::Graphics::Direct3D12::*;
    match dimension {
        D3D12_RESOURCE_DIMENSION_TEXTURE1D => Some(if array { RtvKind::Texture1DArray } else { RtvKind::Texture1D }),
        D3D12_RESOURCE_DIMENSION_TEXTURE2D => Some(if array { RtvKind::Texture2DArray } else { RtvKind::Texture2D }),
        D3D12_RESOURCE_DIMENSION_TEXTURE3D => Some(RtvKind::Texture3D),
        _ => None,
    }
}

/// One clear spans the selected array slices of a mip, or all its depth for 3D.
fn clear_view(
    desc: &D3D12_RESOURCE_DESC,
    kind: RtvKind,
    mip: u32,
    slice_range: &std::ops::Range<u32>,
) -> D3D12_RENDER_TARGET_VIEW_DESC {
    use windows::Win32::Graphics::Direct3D12::*;
    let mut view = D3D12_RENDER_TARGET_VIEW_DESC { Format: desc.Format, ..Default::default() };
    match kind {
        RtvKind::Texture3D => {
            view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE3D;
            view.Anonymous.Texture3D = D3D12_TEX3D_RTV { MipSlice: mip, FirstWSlice: 0, WSize: u32::MAX };
        }
        RtvKind::Texture2DArray => {
            view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DARRAY;
            view.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_RTV {
                MipSlice: mip,
                FirstArraySlice: slice_range.start,
                ArraySize: slice_range.len() as u32,
                PlaneSlice: 0,
            };
        }
        RtvKind::Texture2D => {
            view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2D;
            view.Anonymous.Texture2D = D3D12_TEX2D_RTV { MipSlice: mip, PlaneSlice: 0 };
        }
        RtvKind::Texture1DArray => {
            view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1DARRAY;
            view.Anonymous.Texture1DArray = D3D12_TEX1D_ARRAY_RTV {
                MipSlice: mip,
                FirstArraySlice: slice_range.start,
                ArraySize: slice_range.len() as u32,
            };
        }
        RtvKind::Texture1D => {
            view.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1D;
            view.Anonymous.Texture1D = D3D12_TEX1D_RTV { MipSlice: mip };
        }
    }
    view
}

/// Clears subresource range `sub` (a [`Texture::sub`]) of render target
/// `texture`, in RENDER_TARGET, to zero.
fn clear_range(list: &ID3D12GraphicsCommandList7, texture: &ID3D12Resource, sub: [u32; 6]) {
    use windows::Win32::Graphics::Direct3D12::*;
    // SAFETY: a plain query on a live resource.
    let desc = unsafe { texture.GetDesc() };
    let (mip_range, slice_range) = clear_view_ranges(&desc, sub);
    if mip_range.is_empty() || slice_range.is_empty() {
        return;
    }
    let Some(kind) = rtv_kind(desc.Dimension, desc.DepthOrArraySize > 1) else { return };
    let Some(host) = crate::host::host() else { return };
    RTV_VIEWS.with(|views| {
        let held = views.borrow();
        let Some(views) = held.as_ref() else { return };
        for (slot, mip) in mip_range.enumerate() {
            let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views.start + slot * views.step };
            let view = clear_view(&desc, kind, mip, &slice_range);
            // SAFETY: cleared_slots reserved a slot per mip on this thread;
            // clear_view_ranges bounds the view to the live texture.
            unsafe {
                host.device.CreateRenderTargetView(texture, Some(&view), handle);
                list.ClearRenderTargetView(handle, &[0.0; 4], None);
            }
        }
    });
}

/// The mips and slices [`clear_range`] clears for a barrier's subresource
/// range `sub` of a texture of `mips` levels and `slices` slices: all, one
/// subresource by index (`sub[1] == 0`), or a range of each, cut to the
/// texture's.
fn clear_ranges(mips: u32, slices: u32, sub: [u32; 6]) -> (std::ops::Range<u32>, std::ops::Range<u32>) {
    if sub[0] == ALL_SUBRESOURCES {
        (0..mips, 0..slices)
    } else if sub[1] == 0 {
        let (mip, slice) = (sub[0] % mips, (sub[0] / mips) % slices);
        (mip..mip + 1, slice..slice + 1)
    } else {
        // (A count may be `u32::MAX`, all that remain: as `twin_copy_indices`.)
        (sub[0]..sub[0].saturating_add(sub[1]).min(mips), sub[2]..sub[2].saturating_add(sub[3].max(1)).min(slices))
    }
}

/// A legacy transition of the title's (`ResourceBarrier`) of title texture
/// `resource` from state `before` to `after`, of one subresource or all
/// (`u32::MAX`): the texture barrier between the layouts the specification
/// gives the two states, with every access either holds, recorded as a
/// title entry is ([`title_groups`]). A title texture is driven by
/// enhanced barriers alone.
///
/// This one is the layer's, around work of its own or of a runtime it hands
/// the list to (an upscaler's passes, which take the texture in the state
/// after): it is in the list when the call returns, with whatever the
/// title's barriers had queued (`LARP_LAZY_BARRIERS`). The title's own
/// transitions go through [`title_transitions`] and may wait in the queue.
pub(crate) fn title_transition(list: &HostList, resource: usize, subresource: u32, before: u32, after: u32) {
    title_transitions(
        list,
        &[Transition {
            resource,
            subresource,
            before,
            after,
        }],
    );
    flush_lazy(list);
}

/// Records a legacy texture transition from `before` to `after`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Transition {
    pub(crate) resource: usize,
    pub(crate) subresource: u32,
    pub(crate) before: u32,
    pub(crate) after: u32,
}

/// Records title texture transitions in input order, batching only
/// transitions that can safely share an enhanced-barrier call. Each run
/// contains at most one transition per resource and respects the API record
/// limit.
pub(crate) fn title_transitions(list: &HostList, transitions: &[Transition]) {
    if transitions.is_empty() {
        return;
    }
    thread_local! {
        static SCRATCH: std::cell::RefCell<(Vec<TextureRecord>, crate::host::FastSet<usize>)> =
            Default::default();
    }
    SCRATCH.with_borrow_mut(|(records, seen)| {
        for run in transition_runs(transitions, seen) {
            records.clear();
            records.extend(run.iter().map(|t| TextureRecord {
                sync: [SYNC_ALL, SYNC_ALL],
                access: [ACCESS_COMMON, ACCESS_COMMON],
                layout: [state_layout(t.before), state_layout(t.after)],
                resource: t.resource,
                sub: [t.subresource, 0, 0, 0, 0, 0],
                flags: 0,
                _pad: 0,
            }));
            let group = Group {
                kind: GROUP_TEXTURE,
                count: records.len() as u32,
                records: records.as_ptr().cast(),
            };
            title_groups(list, 1, std::ptr::from_ref(&group).cast());
        }
    });
}

/// Splits before a repeated resource or the enhanced-barrier record limit.
/// Entries in one enhanced-barrier call are unordered, so a resource can
/// occur only once in each run.
/// Host-copy lookup promotes to an Arc-identity map after 64 distinct copies,
/// so the full API record limit does not cause a quadratic lookup.
fn transition_runs<'a>(
    transitions: &'a [Transition],
    seen: &'a mut crate::host::FastSet<usize>,
) -> impl Iterator<Item = &'a [Transition]> + 'a {
    let mut start = 0;
    std::iter::from_fn(move || {
        if start == transitions.len() {
            return None;
        }
        seen.clear();
        let limit = (start + MOST_RECORDS as usize).min(transitions.len());
        let mut end = start;
        while end < limit && seen.insert(transitions[end].resource) {
            end += 1;
        }
        let run = &transitions[start..end];
        start = end;
        Some(run)
    })
}

/// The title's wait for earlier work (pipeline sync 0x420) on `list`: a
/// global barrier ALL / COMMON to ALL / COMMON.
pub(crate) fn sync_wait(list: &HostList) {
    flush(list);
    list.noted_barrier();
    #[cfg(feature = "diagnostics")]
    crate::passes::by(stats::SITE_SYNC);
    record(&list.list7, &[FULL], &[]);
    if let Some(lazy) = &list.pending_barriers.lazy {
        lazy.clear_all_dirty();
    }
    list.after_full_barrier.store(true, std::sync::atomic::Ordering::Relaxed);
    #[cfg(feature = "diagnostics")]
    recorded(list, stats::SITE_SYNC);
}

/// The title's wait for earlier work as [`sync_wait`] records it, into
/// `list`, a list of ours; the error of its cast to
/// `ID3D12GraphicsCommandList7` if that fails (the host device's lists
/// have the interface, `crate::host` `enhanced_barriers`).
pub(crate) fn sync_on(list: &ID3D12GraphicsCommandList) -> windows::core::Result<()> {
    record(&list.cast()?, &[FULL], &[]);
    Ok(())
}

/// What `crate::barriers` keeps of a host list's draws and barrier calls
/// (`crate::host::HostList::barrier_marks`), for the list numbered `id`
/// ([`HostList::id`]): taken anew when the number is not the list's now.
#[cfg(feature = "diagnostics")]
#[derive(Default)]
pub(crate) struct Marks {
    id: u64,
    /// A key of the target set of the list's last draw, and the barrier
    /// calls recorded since ([`drawn`]).
    targets: u64,
    since_draw: u32,
    /// Barrier calls of any kind recorded into the list ([`recorded`],
    /// [`other_barrier`]).
    calls: u64,
    /// The title's barrier calls ordering execute-indirect after them, and
    /// its syncs 0x420 ([`title_ordered_indirect`]).
    ordering: u64,
    /// The layout the title's barriers in this list last stated of each
    /// texture they named ([`stated`]): of the whole texture, or none where
    /// its last entry named a range of subresources.
    stated: std::collections::HashMap<usize, Option<u32>>,
    /// The uses in this list of textures no barrier of the list had named,
    /// each its texture, the host state the use needs and the use's place
    /// in the code: counted when the list is submitted ([`submitted`]).
    pending: Vec<(usize, u32, (&'static str, u32))>,
}

#[cfg(feature = "diagnostics")]
fn marks(list: &HostList) -> Option<std::sync::MutexGuard<'_, Marks>> {
    // Gate both sides here so no list queues uses that submission won't drain.
    if !crate::copystat::deep_checks() {
        return None;
    }
    let mut marks = list.barrier_marks();
    let id = list.id();
    if marks.id != id {
        *marks = Marks { id, ..Default::default() };
    }
    Some(marks)
}

/// Diagnostics: the layouts a title call states of its textures are kept
/// for the list ([`Marks::stated`]), for [`used`] and
/// [`submitted`]. (A texture a call names both whole and by a range counts
/// as named by the range: the call's order between the two is not kept.)
#[cfg(feature = "diagnostics")]
fn stated(list: &HostList, read: &Read) {
    if read.told.is_empty() && read.ranged_named.is_empty() {
        return;
    }
    let Some(mut marks) = marks(list) else { return };
    for &(resource, after) in &read.told {
        marks.stated.insert(resource, Some(after));
    }
    for &resource in &read.ranged_named {
        marks.stated.insert(resource, None);
    }
}

/// The host states a texture in layout `layout` (a `D3D12_BARRIER_LAYOUT`)
/// may be used in, by the enhanced barriers specification's table of the
/// accesses each layout is compatible with: shader reads 0x40 | 0x80, depth
/// read 0x20 and write 0x10, render target 0x4, unordered access 0x8, copy
/// destination 0x400 and source 0x800, resolve destination 0x1000 and
/// source 0x2000; as the host has the title's layout ([`side`]). A layout
/// not in the table holds none.
#[cfg(feature = "diagnostics")]
fn layout_holds(layout: u32) -> u32 {
    const SHADER: u32 = 0x40 | 0x80;
    match layout {
        // COMMON; GENERIC_READ.
        0 => SHADER | 0x400 | 0x800,
        1 => SHADER | 0x800,
        // RENDER_TARGET, UNORDERED_ACCESS, DEPTH_STENCIL_WRITE and _READ,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST, RESOLVE_SOURCE and _DEST.
        2 => 0x4,
        3 => 0x8,
        4 => 0x10 | 0x20,
        5 => 0x20,
        // (GENERIC_READ on the host, [`side`].)
        6 => SHADER | 0x800,
        7 => 0x800,
        8 => 0x400,
        9 => 0x2000,
        10 => 0x1000,
        // The back buffer handed to the display: the common layout on the
        // host ([`side`]).
        31 => SHADER | 0x400 | 0x800,
        // The direct queue's COMMON, GENERIC_READ, UNORDERED_ACCESS,
        // SHADER_RESOURCE, COPY_SOURCE, COPY_DEST.
        18 => SHADER | 0x400 | 0x800 | 0x8,
        19 => SHADER | 0x800 | 0x20 | 0x2000,
        20 => 0x8,
        21 => SHADER,
        22 => 0x800,
        23 => 0x400,
        _ => 0,
    }
}

/// Diagnostics: a command of the title's in `list` uses title texture
/// `resource` in a way that needs host state `wanted` (the legacy state of
/// the use: a target, a depth target read or written, a shader's read or
/// unordered access, a copy's or resolve's side), at `at` in the code.
/// Counted by what the title's own barriers said of the texture
/// ([`stats::Moved`]): the layer records no layout change for the use, so
/// the layout the title states must hold it. With a barrier of the texture
/// in the list already, by that; else when the list is submitted
/// ([`submitted`]), by the barriers of the lists submitted before it: the
/// title states a list's first use of a texture in a list of its own,
/// recorded when the lists are submitted and submitted ahead of them
/// (`gctx_barrier_record_transition`'s first uses).
#[cfg(feature = "diagnostics")]
pub(crate) fn used(list: &HostList, resource: usize, wanted: u32, at: &'static std::panic::Location<'static>) {
    use stats::Moved;
    let site = (at.file(), at.line());
    let said = {
        let Some(mut marks) = marks(list) else { return };
        let Some(&said) = marks.stated.get(&resource) else {
            marks.pending.push((resource, wanted, site));
            return;
        };
        said
    };
    count_move(said, wanted, site, [Moved::Stated, Moved::Other, Moved::Ranged]);
}

/// Diagnostics: `list` is submitted, in the title's order. Its uses of
/// textures no barrier of its own had named ([`used`]) are counted
/// by what the lists submitted before it said, and what its own barriers
/// say is kept for the lists after it ([`stats::NAMED`]).
#[cfg(feature = "diagnostics")]
pub(crate) fn submitted(list: &HostList) {
    use stats::Moved;
    let (pending, stated) = {
        let Some(mut marks) = marks(list) else { return };
        let stated: Vec<(usize, Option<u32>)> = marks.stated.iter().map(|(&r, &s)| (r, s)).collect();
        (std::mem::take(&mut marks.pending), stated)
    };
    if pending.is_empty() && stated.is_empty() {
        return;
    }
    let said: Vec<Option<Option<u32>>> = {
        let mut named = stats::NAMED.lock().unwrap_or_else(|e| e.into_inner());
        let named = named.get_or_insert_with(Default::default);
        let said = pending.iter().map(|p| named.get(&p.0).copied()).collect();
        named.extend(stated);
        said
    };
    for (&(_, wanted, site), said) in pending.iter().zip(said) {
        match said {
            Some(said) => count_move(said, wanted, site, [Moved::EarlierStated, Moved::EarlierOther, Moved::EarlierRanged]),
            None => count_move(None, wanted, site, [Moved::Never; 3]),
        }
    }
}

/// One use counted ([`stats::MOVED`]): `said`, the layout
/// the title's last barrier left the whole texture in (none: it named a
/// range), holds host state `wanted`, does not, or is none, as `classes`.
#[cfg(feature = "diagnostics")]
fn count_move(said: Option<u32>, wanted: u32, site: (&'static str, u32), classes: [stats::Moved; 3]) {
    // (The common state, no bit: held by the common layouts alone.)
    let holds = |layout: u32| {
        if wanted == 0 { matches!(layout, 0 | 18) } else { layout_holds(layout) & wanted == wanted }
    };
    let class = match said {
        Some(layout) if holds(layout) => classes[0],
        Some(layout) => {
            let mut other = stats::MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner());
            *other.get_or_insert_with(Default::default).entry((layout, wanted)).or_insert(0) += 1;
            classes[1]
        }
        None => classes[2],
    };
    let mut moved = stats::MOVED.lock().unwrap_or_else(|e| e.into_inner());
    moved.get_or_insert_with(Default::default).entry(site).or_insert([0; 7])[class as usize] += 1;
}

/// A host barrier call of site `site` was recorded into `list`.
#[cfg(feature = "diagnostics")]
pub(crate) fn recorded(list: &HostList, site: usize) {
    stats::add(site, 1);
    let Some(mut marks) = marks(list) else { return };
    marks.since_draw += 1;
    marks.calls += 1;
}

/// A barrier call of no site above was recorded into `list` (the title's
/// legacy barriers): for [`epochs`] only.
#[cfg(feature = "diagnostics")]
pub(crate) fn other_barrier(list: &HostList) {
    if let Some(mut marks) = marks(list) {
        marks.calls += 1;
    }
}

/// A title barrier call with an entry ordering execute-indirect after it,
/// or a sync 0x420, was recorded into `list`: for [`epochs`].
#[cfg(feature = "diagnostics")]
pub(crate) fn title_ordered_indirect(list: &HostList) {
    if let Some(mut marks) = marks(list) {
        marks.ordering += 1;
    }
}

/// The barrier calls of any kind recorded into `list` so far, and the
/// title's calls ordering execute-indirect ([`Marks`]): what
/// `crate::draw::State`'s count of unordered views compares. Absent when
/// the checks are disabled.
#[cfg(feature = "diagnostics")]
pub(crate) fn epochs(list: &HostList) -> Option<(u64, u64)> {
    let marks = marks(list)?;
    Some((marks.calls, marks.ordering))
}

/// A draw into the target set `targets` (a key of its handles) is
/// recorded into `list`: the barrier calls recorded since the list's last
/// draw into the same set are counted (each may end a render pass that
/// the draws could have shared).
#[cfg(feature = "diagnostics")]
pub(crate) fn drawn(list: &HostList, targets: u64) {
    let Some(mut marks) = marks(list) else { return };
    if marks.targets == targets {
        stats::add(stats::BETWEEN_DRAWS, u64::from(marks.since_draw));
    }
    marks.targets = targets;
    marks.since_draw = 0;
}

/// What orders the record of an indirect execution of the title's own
/// record on the host (counted).
#[cfg(feature = "diagnostics")]
pub(crate) enum Execution {
    /// Unclamped, the record in an unordered access range bound earlier in
    /// its host list; whether a title barrier ordering execute-indirect
    /// stands after the last such bind.
    Bound(bool),
    /// Unclamped, the record bound as a UAV nowhere earlier in its host
    /// list (written in another list, or not by a shader).
    Elsewhere,
    /// Clamped (the clamp reads the record in a shader).
    Clamped,
}

/// An indirect execution of the title's record, `first` of its host list.
#[cfg(feature = "diagnostics")]
pub(crate) fn execution(e: Execution, first: bool) {
    stats::add(
        match e {
            Execution::Bound(true) => stats::INDIRECT_BOUND_ORDERED,
            Execution::Bound(false) => stats::INDIRECT_BOUND_OPEN,
            Execution::Elsewhere => stats::INDIRECT_ELSEWHERE,
            Execution::Clamped => stats::INDIRECT_CLAMPED,
        },
        1,
    );
    if first {
        stats::add(stats::INDIRECT_FIRST, 1);
    }
}

/// A command binding an unordered access view that a command which may
/// store bound earlier in its host list, with no barrier call between
/// (`indirect`: an indirect execution), counted.
#[cfg(feature = "diagnostics")]
pub(crate) fn unordered(indirect: bool) {
    stats::add(if indirect { stats::UNORDERED_INDIRECT } else { stats::UNORDERED_OTHER }, 1);
}

/// A pipeline sync of the title's: vt+0x418 (`cache`, a cache write-back
/// or invalidate) or vt+0x420 (a wait for earlier work), counted and noted.
#[cfg(feature = "diagnostics")]
pub(crate) fn sync_seen(list: &HostList, cache: bool, flags: u32, control: u32, recorded: &str) {
    stats::add(if cache { stats::SYNC_418 } else { stats::SYNC_420 }, 1);
    list.note_op(|| {
        format!(
            "pipeline sync {} flags {flags:#x} control {control:#x}: {recorded}",
            if cache { "0x418 (caches)" } else { "0x420 (wait for earlier work)" }
        )
    });
}

#[cfg(test)]
mod coalesce_tests {
    use super::{
        ACCESS_COMMON, ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_INDIRECT_ARGUMENT,
        ACCESS_SHADER_RESOURCE, ACCESS_UNORDERED_ACCESS, FULL, Global, Read, SYNC_ALL,
        SYNC_ALL_SHADING, SYNC_COMPUTE_SHADING, SYNC_COPY, SYNC_EXECUTE_INDIRECT,
    };

    #[test]
    fn duplicate_global_barriers_collapse_to_one() {
        let g = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let mut read = Read { kept: vec![g; 32], ..Default::default() };
        read.coalesce_globals();
        assert_eq!(read.kept, vec![g]);
    }

    #[test]
    fn full_barrier_subsumes_all_others() {
        let narrow = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
        };
        let mut read = Read { kept: vec![narrow, FULL, narrow], ..Default::default() };
        read.coalesce_globals();
        assert_eq!(read.kept, vec![FULL]);
    }

    #[test]
    fn broader_barrier_subsumes_narrower_in_either_order() {
        let narrow = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        };
        let broad = Global {
            sync: [SYNC_COMPUTE_SHADING | SYNC_COPY, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };

        let mut forward = Read { kept: vec![broad, narrow], ..Default::default() };
        forward.coalesce_globals();
        assert_eq!(forward.kept, vec![broad]);

        let mut reverse = Read { kept: vec![narrow, broad], ..Default::default() };
        reverse.coalesce_globals();
        assert_eq!(reverse.kept, vec![broad]);
    }

    #[test]
    fn incomparable_barriers_are_both_preserved() {
        let a = Global {
            sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
        };
        let b = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
        };
        let mut read = Read { kept: vec![a, b, a, b], ..Default::default() };
        read.coalesce_globals();
        assert_eq!(read.kept, vec![a, b]);
    }

    #[test]
    fn specific_access_never_subsumes_access_common_and_widen_coalesces() {
        let specific = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        let common = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_COMMON, ACCESS_COMMON],
        };
        assert!(!specific.subsumes(common));
        assert!(common.subsumes(specific));

        // After widen(), an execute-indirect barrier and an already-widened one match and merge.
        let raw_indirect = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        let pre_widened = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE],
        };
        let mut read = Read { kept: vec![raw_indirect, pre_widened], ..Default::default() };
        read.normalize_globals();
        read.coalesce_globals();
        assert_eq!(read.kept, vec![pre_widened]);
    }
}

#[cfg(feature = "diagnostics")]
pub(crate) mod stats {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use super::Global;

    pub(crate) const CALLS: usize = 0;
    pub(crate) const BUFFER_ENTRIES: usize = 1;
    pub(crate) const TEXTURE_ENTRIES: usize = 2;
    pub(crate) const PASSED: usize = 3;
    pub(crate) const DROPPED_BEFORE: usize = 4;
    pub(crate) const DROPPED_AFTER: usize = 5;
    pub(crate) const EMPTY_CALLS: usize = 6;
    pub(crate) const UNKNOWN_GROUPS: usize = 7;
    pub(crate) const UNKNOWN_VALUES: usize = 8;
    pub(crate) const CALLS_ORDERING_INDIRECT: usize = 9;
    pub(crate) const INDIRECT_FIRST: usize = 10;
    pub(crate) const INDIRECT_BOUND_ORDERED: usize = 11;
    pub(crate) const INDIRECT_BOUND_OPEN: usize = 12;
    pub(crate) const INDIRECT_ELSEWHERE: usize = 13;
    pub(crate) const INDIRECT_CLAMPED: usize = 14;
    pub(crate) const SITE_TITLE: usize = 15;
    pub(crate) const SITE_COPY_BEFORE: usize = 16;
    pub(crate) const SITE_COPY_BETWEEN: usize = 17;
    pub(crate) const SITE_COPY_AFTER: usize = 18;
    pub(crate) const SITE_DUMP: usize = 19;
    pub(crate) const SITE_SYNC: usize = 20;
    pub(crate) const BETWEEN_DRAWS: usize = 21;
    pub(crate) const SYNC_418: usize = 22;
    pub(crate) const SYNC_420: usize = 23;
    pub(crate) const SITE_CLAMP_AFTER: usize = 24;
    pub(crate) const UNORDERED_INDIRECT: usize = 25;
    pub(crate) const UNORDERED_OTHER: usize = 26;
    pub(crate) const ANY_ACCESS: usize = 27;
    pub(crate) const TEXTURES_PASSED: usize = 28;
    pub(crate) const TEXTURES_REFUSED: usize = 29;
    pub(crate) const BRACKETS: usize = 30;
    pub(crate) const TWINS_IN: usize = 31;
    pub(crate) const TWINS_OUT: usize = 32;
    pub(crate) const TWINS_NOT: usize = 33;
    pub(crate) const SITE_STRUCTURE_COPY_BEFORE: usize = 34;
    pub(crate) const SITE_STRUCTURE_COPY_AFTER: usize = 35;
    pub(crate) const SITE_WINDOW_VISIBILITY: usize = 36;
    pub(crate) const SITE_RT_BEFORE: usize = 37;
    pub(crate) const SITE_RT_AFTER: usize = 38;
    const READS_ELIDED: usize = 39;
    const SPLIT_BEGINS_KEPT: usize = 40;
    pub(crate) const RT_GLOBAL_UAV_NARROWED: usize = 41;
    pub(crate) const PRELUDE_GLOBAL_UAV_NARROWED: usize = 42;
    pub(crate) const BUDGET_OPS_SAVED: usize = 43;
    const BUFFER_NARROWED: usize = 44;
    const FALLBACK: usize = BUFFER_NARROWED + 1;
    const COPY_GLOBAL: usize = FALLBACK + super::Fallback::Disabled as usize + 1;
    const COPY_NARROWED: usize = COPY_GLOBAL + 1;
    const COPY_SITES: usize = COPY_NARROWED + 1;
    const COUNTERS: usize = COPY_SITES + 8;

    pub(crate) fn note_rt_global_uav_narrowed() {
        add(RT_GLOBAL_UAV_NARROWED, 1);
    }

    pub(crate) fn note_prelude_global_uav_narrowed() {
        add(PRELUDE_GLOBAL_UAV_NARROWED, 1);
    }

    pub(crate) fn note_budget_ops_saved() {
        add(BUDGET_OPS_SAVED, 1);
    }

    pub(super) fn copy_wait(narrowed: bool, site: super::CopySite) {
        let slot = COPY_SITES + 2 * site as usize + usize::from(narrowed);
        BATCH.with_borrow_mut(|b| b.buffers[slot - BUFFER_NARROWED] += 1);
        let index = if narrowed { COPY_NARROWED } else { COPY_GLOBAL };
        BATCH.with_borrow_mut(|b| b.buffers[index - BUFFER_NARROWED] += 1);
    }

    #[cfg(all(test, feature = "diagnostics"))]
    pub(super) fn buffer_counts() -> [u64; 3] {
        BATCH.with_borrow_mut(Batch::flush);
        [BUFFER_NARROWED, COPY_NARROWED, COPY_GLOBAL].map(count)
    }

    /// Count title buffer decisions on the recording thread.
    pub(super) fn buffer(reason: Option<super::Fallback>, count: u64) {
        let index = reason.map_or(0, |r| 1 + r as usize);
        BATCH.with_borrow_mut(|b| b.buffers[index] += count);
    }

    static COUNT: [AtomicU64; COUNTERS] = [const { AtomicU64::new(0) }; COUNTERS];
    /// Entries by their four values (all read, kept or not).
    pub(crate) static PAIRS: Mutex<Option<HashMap<Global, u64>>> = Mutex::new(None);
    /// Buffer entries by the object they name.
    pub(crate) static OBJECTS: Mutex<Option<HashMap<usize, u64>>> = Mutex::new(None);

    #[cfg(all(test, feature = "diagnostics"))]
    pub(crate) fn count(c: usize) -> u64 {
        COUNT[c].load(Relaxed)
    }

    pub(crate) fn add(c: usize, n: u64) {
        COUNT[c].fetch_add(n, Relaxed);
    }

    // Publish once per 64 title calls and on thread exit. A reporting
    // interval may lag by at most 63 calls per other recording thread.
    #[derive(Default)]
    struct Batch {
        calls: u32,
        reads: u64,
        split_kept: u64,
        empty: u64,
        buffers: [u64; COUNTERS - BUFFER_NARROWED],
    }

    impl Batch {
        fn flush(&mut self) {
            for (counter, value) in [
                (READS_ELIDED, self.reads),
                (SPLIT_BEGINS_KEPT, self.split_kept),
                (EMPTY_CALLS, self.empty),
            ] {
                if value != 0 {
                    add(counter, value);
                }
            }
            self.calls = 0;
            self.reads = 0;
            for (i, counter) in self.buffers.iter_mut().enumerate() {
                if *counter != 0 {
                    add(BUFFER_NARROWED + i, std::mem::take(counter));
                }
            }
            self.split_kept = 0;
            self.empty = 0;
        }
    }

    impl Drop for Batch {
        fn drop(&mut self) {
            self.flush();
        }
    }

    thread_local! {
        static BATCH: std::cell::RefCell<Batch> = Default::default();
    }

    /// Count skipped reads and calls, and split begins sent through FULL.
    pub(super) fn elisions(reads: u32, split_kept: u32, empty: bool) {
        BATCH.with_borrow_mut(|batch| {
            batch.reads += u64::from(reads);
            batch.split_kept += u64::from(split_kept);
            batch.empty += u64::from(empty);
            batch.calls += 1;
            if batch.calls == 64 {
                batch.flush();
            }
        });
    }

    #[test]
    fn elision_counts_publish_in_batches() {
        BATCH.with_borrow_mut(Batch::flush);
        for _ in 0..63 {
            elisions(2, 1, true);
        }
        BATCH.with_borrow(|b| assert_eq!((b.calls, b.reads, b.split_kept, b.empty), (63, 126, 63, 63)));
        elisions(0, 0, false);
        BATCH.with_borrow(|b| assert_eq!((b.calls, b.reads, b.split_kept, b.empty), (0, 0, 0, 0)));
    }

    /// What the title's barriers said of a texture a command of the
    /// title's uses (`super::used`). The last one in the same list: left the
    /// whole texture in a layout that holds the use; in one that does not;
    /// named a range of its subresources. With none in the list yet, the
    /// last one of the lists submitted before it (`super::submitted`), the
    /// same three. Or no barrier of the title's in a list submitted before
    /// named the texture.
    #[derive(Clone, Copy)]
    pub(crate) enum Moved {
        Stated = 0,
        Other = 1,
        Ranged = 2,
        EarlierStated = 3,
        EarlierOther = 4,
        EarlierRanged = 5,
        Never = 6,
    }
    /// The uses by their place in the code and [`Moved`].
    pub(crate) static MOVED: Mutex<Option<HashMap<(&'static str, u32), [u64; 7]>>> = Mutex::new(None);
    /// Those of [`Moved::Other`] and [`Moved::EarlierOther`] by the
    /// title's layout and the host state the use needs.
    pub(crate) static MOVED_OTHER: Mutex<Option<HashMap<(u32, u32), u64>>> = Mutex::new(None);
    /// The textures a title barrier named in a list submitted so far, each
    /// with the layout the last one left the whole of it in (none: it named
    /// a range), in the order of submission. By the resource object's
    /// address: one made again at an address has what was said of the one
    /// before.
    pub(crate) static NAMED: Mutex<Option<HashMap<usize, Option<u32>>>> = Mutex::new(None);

    /// The barrier lines of the diagnostics report, per frame.
    pub(crate) fn report(frames: f64) {
        BATCH.with_borrow_mut(Batch::flush);
        let c: Vec<f64> = COUNT.iter().map(|a| a.swap(0, Relaxed) as f64 / frames).collect();
        use super::Fallback::*;
        for (i, name) in ["copy_owned", "footprint_upload", "read_back", "copy_into_block"].iter().enumerate() {
            let at = COPY_SITES + 2 * i;
            tracing::debug!("  owned copy waits {name} per frame: targeted {:.2}, global {:.2}", c[at+1], c[at]);
        }
        tracing::debug!("  owned copy waits per frame: buffer {:.2}, global {:.2}", c[COPY_NARROWED], c[COPY_GLOBAL]);
        let fallback = |r: super::Fallback| c[FALLBACK + r as usize];
        tracing::debug!(
            "  title buffers per frame: buffer_narrowed {:.2}, global_fallback_by_reason unknown {:.2}, split {:.2}, \
             range {:.2}, heapfeed {:.2}, poolheap {:.2}, pieces {:.2}, rebind_creation {:.2}, rebind_taken {:.2}, \
             rebind_bufobj {:.2}, rebind_window {:.2}, rebind_uploaded {:.2}, rebind_span {:.2}, carded {:.2}, merge_conflict {:.2}, scope {:.2}, disabled {:.2}",
            c[BUFFER_NARROWED], fallback(Unknown), fallback(Split), fallback(Range), fallback(Heapfeed),
            fallback(Poolheap), fallback(Pieces), fallback(RebindCreation), fallback(RebindTaken), fallback(RebindBufobj),
            fallback(RebindWindow), fallback(RebindUploaded), fallback(RebindSpan), fallback(Carded), fallback(MergeConflict), fallback(Scope), fallback(Disabled),
        );
        let pairs = PAIRS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let objects = OBJECTS.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
        let mut objects: Vec<(usize, u64)> = objects.into_iter().collect();
        objects.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let most = objects.first().map_or_else(
            || "none".to_owned(),
            |&(object, n)| {
                let size = crate::resource::buffer_bytes(object as crate::object::This)
                    .map_or_else(|| "not a title buffer now".to_owned(), |(_, size)| format!("{size:#x} bytes"));
                format!("{:.1} name the most-named object {object:#x} ({size})", n as f64 / frames)
            },
        );
        let others: u64 = objects.iter().skip(1).map(|&(_, n)| n).sum();
        tracing::debug!(
            "  title barriers per frame: {:.1} calls ({:.1} with nothing passed to the host, {:.1} with an entry \
             ordering execute-indirect after it); entries {:.1} buffer, {:.1} texture; of the buffer entries {:.1} \
             kept as global barriers ({:.1} of them given any access, their pair being none a global barrier takes), \
             dropped {:.1} with SyncBefore NONE, {:.1} with SyncAfter NONE and {:.1} covered reads, \
             kept {:.1} split begins as full barriers; of the texture entries {:.1} passed as \
             texture barriers on their host textures and {:.1} not (the host refused the texture; must be 0); {:.1} \
             groups of an unknown type or count and {:.1} entries with a value outside the title's mappings, each \
             made a full barrier; of the buffer entries {most}, {:.1} name {} other objects",
            c[CALLS],
            c[EMPTY_CALLS],
            c[CALLS_ORDERING_INDIRECT],
            c[BUFFER_ENTRIES],
            c[TEXTURE_ENTRIES],
            c[PASSED],
            c[ANY_ACCESS],
            c[DROPPED_BEFORE],
            c[DROPPED_AFTER],
            c[READS_ELIDED],
            c[SPLIT_BEGINS_KEPT],
            c[TEXTURES_PASSED],
            c[TEXTURES_REFUSED],
            c[UNKNOWN_GROUPS],
            c[UNKNOWN_VALUES],
            others as f64 / frames,
            objects.len().saturating_sub(1),
        );
        tracing::debug!(
            "  the layer's own on title textures per frame: {:.1} subresource ranges taken to a copy layout and back at \
             a submission (uploads, the copy back, the capture, the present); at the title's barriers of depth \
             textures with a colour twin, {:.1} twins given what the depth texture holds (entering UNORDERED_ACCESS) \
             and {:.1} depth textures what the twin holds (leaving it), {:.1} not given (a range of a depth texture \
             with a stencil plane; must be 0)",
            c[BRACKETS],
            c[TWINS_IN],
            c[TWINS_OUT],
            c[TWINS_NOT],
        );
        {
            let moved = MOVED.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let other = MOVED_OTHER.lock().unwrap_or_else(|e| e.into_inner()).take().unwrap_or_default();
            let mut sites: Vec<((&'static str, u32), [u64; 7])> = moved.into_iter().collect();
            sites.sort_by_key(|(_, n)| std::cmp::Reverse(n.iter().sum::<u64>()));
            let mut all = [0u64; 7];
            for (_, n) in &sites {
                for (a, n) in all.iter_mut().zip(n) {
                    *a += n;
                }
            }
            let per = |n: u64| n as f64 / frames;
            let row = |n: &[u64; 7]| {
                let n: Vec<String> = n.iter().map(|&n| format!("{:.1}", per(n))).collect();
                n.join(" / ")
            };
            let by_site: Vec<String> = sites
                .iter()
                .take(16)
                .map(|((file, line), n)| format!("{}:{line} {}", file.rsplit(['/', '\\']).next().unwrap_or(file), row(n)))
                .collect();
            let mut other: Vec<((u32, u32), u64)> = other.into_iter().collect();
            other.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
            let other: Vec<String> = other
                .iter()
                .take(8)
                .map(|((layout, wanted), n)| {
                    format!("layout {} for state {wanted:#x} {:.1}", super::layout_name(*layout), per(*n))
                })
                .collect();
            tracing::debug!(
                "  uses of title textures by the title's commands per frame (once a list and texture and kind of use), by \
                 what the title's barriers said of the texture (its last one in the same list left the whole texture \
                 in a layout that holds the use / in one that does not / named a range of it / none in the list yet, \
                 and the last one of the lists submitted before it left it in a layout that holds the use / in one \
                 that does not / named a range of it / no title barrier submitted before named it: a texture the \
                 title does not track, in the common layout): {} in all; by the use's place in the code: {}; those \
                 in a layout that does not hold the use (must be none): {}",
                row(&all),
                by_site.join("; "),
                if other.is_empty() { "none".to_owned() } else { other.join(", ") },
            );
        }
        let mut pairs: Vec<(Global, u64)> = pairs.into_iter().collect();
        pairs.sort_by_key(|&(_, n)| std::cmp::Reverse(n));
        let all = pairs.len();
        let top: Vec<String> =
            pairs.iter().take(10).map(|(g, n)| format!("{} {:.1}", g.text(), *n as f64 / frames)).collect();
        tracing::debug!(
            "  title barrier entries per frame by their values, the ten most frequent of {all}: {}",
            top.join(", ")
        );
        tracing::debug!(
            "  indirect executions of the title's own record per frame, by what orders the record: {:.1} unclamped \
             with the record in a UAV range bound earlier in its host list, {:.1} of them with a title barrier \
             ordering execute-indirect after the last such bind and {:.1} with none; {:.1} unclamped with the record \
             bound as a UAV nowhere earlier in its host list (written in another list or not by a shader: the dump's \
             scan places them); {:.1} clamped; {:.1} the first of their host list",
            c[INDIRECT_BOUND_ORDERED] + c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_BOUND_ORDERED],
            c[INDIRECT_BOUND_OPEN],
            c[INDIRECT_ELSEWHERE],
            c[INDIRECT_CLAMPED],
            c[INDIRECT_FIRST],
        );
        tracing::debug!(
            "  commands per frame binding an unordered access view that a command which may store bound earlier in \
             the same host list, with no barrier call between: {:.1} indirect executions, {:.1} draws and dispatches \
             (views: textures by resource, buffers by title range, root views by address and set size, a table \
             entry's first view; views a program picks from the heap by index are not seen)",
            c[UNORDERED_INDIRECT],
            c[UNORDERED_OTHER],
        );
        tracing::debug!(
            "  host barrier calls per frame by site: {:.1} for the title's groups, {:.1} before, {:.1} between and \
             {:.1} after copies on the card, {:.1} before and {:.1} after copies of ray-tracing structures, {:.1} \
             before and {:.1} after ray-tracing batches, {:.1} \
             before the dump's copies, {:.1} for pipeline syncs, {:.1} after a clamp, {:.1} after window \
             visibility; {:.1} of these between \
             two draws of one target set in a host list (an upper bound on the render passes they end); pipeline \
             syncs seen: {:.1} 0x420, {:.1} 0x418",
            c[SITE_TITLE],
            c[SITE_COPY_BEFORE],
            c[SITE_COPY_BETWEEN],
            c[SITE_COPY_AFTER],
            c[SITE_STRUCTURE_COPY_BEFORE],
            c[SITE_STRUCTURE_COPY_AFTER],
            c[SITE_RT_BEFORE],
            c[SITE_RT_AFTER],
            c[SITE_DUMP],
            c[SITE_SYNC],
            c[SITE_CLAMP_AFTER],
            c[SITE_WINDOW_VISIBILITY],
            c[BETWEEN_DRAWS],
            c[SYNC_420],
            c[SYNC_418],
        );
        if c[RT_GLOBAL_UAV_NARROWED] > 0.0
            || c[PRELUDE_GLOBAL_UAV_NARROWED] > 0.0
            || c[BUDGET_OPS_SAVED] > 0.0
        {
            tracing::debug!(
                "  scoped RT/prelude/budget barriers per frame: {:.1} rt_global_uav_narrowed, \
                 {:.1} prelude_global_uav_narrowed, {:.1} budget_ops_saved",
                c[RT_GLOBAL_UAV_NARROWED],
                c[PRELUDE_GLOBAL_UAV_NARROWED],
                c[BUDGET_OPS_SAVED],
            );
        }
    }
}

#[cfg(test)]
pub(crate) mod scope_hardware_test;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn narrow_buffers_defaults_to_nvidia_and_respects_overrides() {
        assert!(narrow_buffers_for(None, true));
        assert!(!narrow_buffers_for(None, false));
        for is_nvidia in [false, true] {
            assert!(narrow_buffers_for(Some(true), is_nvidia));
            assert!(!narrow_buffers_for(Some(false), is_nvidia));
        }
    }

    #[test]
    fn budget_buffer_scope_matches_enhanced_copy_and_compute_uav_rules() {
        let after_zero = budget_buffer_scope(true);
        assert_eq!(after_zero.sync, [SYNC_COPY, SYNC_COMPUTE_SHADING]);
        assert_eq!(after_zero.access, [ACCESS_COPY_DEST, ACCESS_UNORDERED_ACCESS]);

        let before_readback = budget_buffer_scope(false);
        assert_eq!(before_readback.sync, [SYNC_COMPUTE_SHADING, SYNC_COPY]);
        assert_eq!(before_readback.access, [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE]);

        #[cfg(feature = "diagnostics")]
        {
            let rt_before = stats::count(stats::RT_GLOBAL_UAV_NARROWED);
            let prelude_before = stats::count(stats::PRELUDE_GLOBAL_UAV_NARROWED);
            let budget_before = stats::count(stats::BUDGET_OPS_SAVED);
            stats::note_rt_global_uav_narrowed();
            stats::note_prelude_global_uav_narrowed();
            stats::note_budget_ops_saved();
            assert_eq!(stats::count(stats::RT_GLOBAL_UAV_NARROWED), rt_before + 1);
            assert_eq!(stats::count(stats::PRELUDE_GLOBAL_UAV_NARROWED), prelude_before + 1);
            assert_eq!(stats::count(stats::BUDGET_OPS_SAVED), budget_before + 1);
        }
    }

    #[test]
    fn card_constants_uav_requires_the_same_exclusive_shadow() {
        use crate::shadow::{existing_exclusive, install_test_mirror, register, unregister};
        let storage = vec![0u8; 4096];
        let key = storage.as_ptr() as usize;
        let start = key as u64;
        let end = start + storage.len() as u64;
        register(key, start, end - start);
        install_test_mirror(start, key);
        let old = existing_exclusive(start, end).unwrap();
        assert!(eligible_shadow_uav(&old, start, end));
        assert_eq!(narrow_shadow_uav(&old, start, end), narrow_buffers());
        assert!(!eligible_shadow_uav(&old, start, start));
        assert!(!eligible_shadow_uav(&old, end, start));
        install_test_mirror(start, key);
        let current = existing_exclusive(start, end).unwrap();
        assert!(!eligible_shadow_uav(&old, start, end));
        assert!(eligible_shadow_uav(&current, start, end));
        register(key + 256, start + 256, 256);
        assert!(!eligible_shadow_uav(&current, start, end));
        unregister(key + 256, start + 256);
        unregister(key, start);
    }

    macro_rules! mock_deferred_host_list {
        () => {{
            let (mut list, log) = crate::host::pix_test_support::mock_host_list();
            list.pending_barriers = Pending::with_deferred(true);
            (list, log)
        }};
    }

    fn copy_side(id: usize) -> CopySide {
        CopySide::buffer(id, id as u64 * 16, id as u64 * 32, 16).unwrap()
    }

    #[test]
    fn copies_are_immediate_without_batching() {
        use crate::host::pix_test_support::MockListPixOp::*;
        let (list, log) = crate::host::pix_test_support::mock_host_list();
        assert!(!list.pending_barriers.batch_copies());
        for i in [1, 3] {
            assert!(!before_copy(&list, Some([copy_side(i), copy_side(i + 1)])));
            wait(&list, Wait::CopyAfter);
        }
        wait(&list, Wait::WindowVisibility);
        wait(&list, Wait::WindowVisibility);
        let before = || Global(Wait::CopyBefore.global());
        let after = || Global(Wait::CopyAfter.global());
        let visible = || Global(Wait::WindowVisibility.global());
        assert_eq!(*log.ops.lock().unwrap(), [before(), after(), before(), after(), visible(), visible()]);
        list.close();
        log.assert_no_failures();
    }

    #[test]
    fn copy_runs_split_on_raw_war_waw_and_aliases_of_any_earlier_copy() {
        use crate::host::pix_test_support::MockListPixOp::*;
        for hazard in [
            [copy_side(2), copy_side(5)], // RAW
            [copy_side(5), copy_side(1)], // WAR
            [copy_side(5), copy_side(2)], // WAW
            [copy_side(1), copy_side(5)], // repeated source
            [CopySide::buffer(2, 1024, 2048, 8).unwrap(), copy_side(5)], // same resource
            [CopySide::buffer(6, 47, 2048, 8).unwrap(), copy_side(5)], // title overlap
            [copy_side(5), CopySide::buffer(6, 1024, 79, 8).unwrap()], // GPU overlap
        ] {
            let (mut list, log) = crate::host::pix_test_support::mock_host_list();
            list.pending_barriers = Pending::with_copies(false, true);
            assert!(before_copy(&list, Some([copy_side(1), copy_side(2)])));
            assert!(before_copy(&list, Some([copy_side(3), copy_side(4)])));
            assert_eq!(log.ops.lock().unwrap().len(), 1);
            assert!(before_copy(&list, Some(hazard)));
            list.close();
            log.assert_no_failures();
            assert_eq!(*log.ops.lock().unwrap(), [
                Global(Wait::CopyBefore.global()), Global(Wait::CopyAfter.global()),
                Global(Wait::CopyBefore.global()), Global(Wait::CopyAfter.global()), Close,
            ]);
        }
    }

    #[test]
    fn unknown_copy_storage_and_staging_break_the_run_immediately() {
        use crate::host::pix_test_support::MockListPixOp::*;
        assert!(CopySide::buffer(1, 1, 0, 4).is_none());
        assert!(CopySide::buffer(1, u64::MAX, 1, 4).is_none());
        assert!(CopySide::buffer(1, 1, u64::MAX, 4).is_none());
        for sides in [None, Some([copy_side(4), copy_side(4)])] {
            let (mut list, log) = crate::host::pix_test_support::mock_host_list();
            list.pending_barriers = Pending::with_copies(false, true);
            assert!(before_copy(&list, Some([copy_side(1), copy_side(2)])));
            assert!(!before_copy(&list, sides));
            assert_eq!(*log.ops.lock().unwrap(), [
                Global(Wait::CopyBefore.global()), Global(Wait::CopyAfter.global()), Global(Wait::CopyBefore.global()),
            ]);
            wait(&list, Wait::CopyAfter);
            list.close();
            log.assert_no_failures();
            assert_eq!(log.ops.lock().unwrap().len(), 5);
        }
    }

    #[test]
    fn rt_post_scopes_match_the_queue() {
        for (compute, shading) in [(true, SYNC_COMPUTE_SHADING), (false, SYNC_ALL_SHADING)] {
            let g = rt_post_global(compute);
            assert_eq!(g.sync[0], SYNC_BUILD_RTAS | SYNC_COPY_RTAS | SYNC_COMPUTE_SHADING);
            assert_eq!(g.sync[1], shading | SYNC_BUILD_RTAS | SYNC_COPY_RTAS | SYNC_COPY);
            assert_eq!(g.access[0], ACCESS_RTAS_WRITE | ACCESS_UNORDERED_ACCESS);
            assert_eq!(
                g.access[1],
                ACCESS_RTAS_READ | ACCESS_RTAS_WRITE | ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS | ACCESS_COPY_SOURCE
            );
        }
    }

    #[cfg(feature = "diagnostics")]
    #[test]
    fn only_deep_checks_collect_marks_and_submission_drains_uses() {
        let enabled = larp_core::switch::on("LARP_DIAG_CHECKS");
        let (list, _log) = crate::host::pix_test_support::mock_host_list();
        let mut batch = Read::default();
        batch.told.push((11, 0));
        batch.ranged_named.push(12);
        stated(&list, &batch);
        used(&list, 13, 0, std::panic::Location::caller());
        recorded(&list, stats::SITE_TITLE);
        other_barrier(&list);
        title_ordered_indirect(&list);
        drawn(&list, 42);
        assert_eq!(epochs(&list), enabled.then_some((2, 1)));
        {
            let marks = list.barrier_marks();
            assert_eq!(marks.stated.len(), if enabled { 2 } else { 0 });
            assert_eq!(marks.pending.len(), usize::from(enabled));
            assert_eq!(marks.targets, if enabled { 42 } else { 0 });
        }
        submitted(&list);
        assert!(list.barrier_marks().pending.is_empty());
    }

    #[test]
    fn default_off_deferred_rt_hooks_are_no_ops() {
        use crate::host::pix_test_support::MockListPixOp::*;
        let (list, log) = crate::host::pix_test_support::mock_host_list();
        assert!(!list.pending_barriers.is_enabled());

        begin_rt(&list, false, [(10, 20)].into_iter());
        flush(&list);
        begin_rt(&list, true, [(30, 40)].into_iter());
        list.pending_barriers.clear();
        list.close();
        log.assert_no_failures();

        let ops = log.ops.lock().unwrap();
        assert_eq!(ops.as_slice(), &[Close]);
        assert!(!list.pending_barriers.active.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[test]
    fn deferred_rt_orders_ranges_levels_and_close() {
        use crate::host::pix_test_support::MockListPixOp::*;
        let (list, log) = mock_deferred_host_list!();
        let post = Global(rt_post_global(false));
        begin_rt(&list, false, [(10, 20), (100, 110)].into_iter());
        begin_rt(&list, false, [(20, 30)].into_iter());
        assert_eq!(log.ops.lock().unwrap().len(), 1);
        begin_rt(&list, false, [(105, 106)].into_iter());
        assert_eq!(log.ops.lock().unwrap()[1], post);
        begin_rt(&list, true, [(40, 50)].into_iter());
        assert_eq!(log.ops.lock().unwrap()[3], post);
        list.close();
        log.assert_no_failures();
        assert_eq!(&log.ops.lock().unwrap()[5..], &[post, Close]);
    }

    #[test]
    fn deferred_rt_flushes_before_exceeding_the_range_limit() {
        use crate::host::pix_test_support::MockListPixOp::*;
        let limit = MAX_RT_RANGES as u64;
        // A two-range copy must not straddle the limit either.
        for used in [limit, limit - 1] {
            let (list, log) = mock_deferred_host_list!();
            for i in 0..used {
                begin_rt(&list, false, [(i, i + 1)].into_iter());
            }
            assert_eq!(log.ops.lock().unwrap().len(), 1);
            let incoming: Vec<_> = (used..=limit).map(|i| (i, i + 1)).collect();
            begin_rt(&list, false, incoming.iter().copied());
            assert_eq!(list.pending_barriers.lock().ranges, incoming);
            list.close();
            log.assert_no_failures();
            let ops = log.ops.lock().unwrap();
            let post = Global(rt_post_global(false));
            assert_eq!(ops.len(), 5);
            assert_eq!(ops[1], post);
            assert_eq!(ops[2], ops[0]);
            assert_eq!(ops[3], post);
            assert_eq!(ops[4], Close);
        }
    }

    #[test]
    fn oversized_rt_run_cannot_share_even_if_only_its_tail_overlaps() {
        use crate::host::pix_test_support::MockListPixOp::*;
        let (list, log) = mock_deferred_host_list!();
        let limit = MAX_RT_RANGES as u64;
        let tail = [(limit, limit + 1)];
        begin_rt(&list, false, tail.into_iter());
        begin_rt(&list, false, (0..=limit).map(|i| (i, i + 1)));
        assert!(list.pending_barriers.lock().ranges.len() <= MAX_RT_RANGES);
        begin_rt(&list, false, tail.into_iter());
        list.close();
        log.assert_no_failures();
        let ops = log.ops.lock().unwrap();
        let post = Global(rt_post_global(false));
        assert_eq!(ops.len(), 7);
        assert_eq!(ops[1], post);
        assert_eq!(ops[3], post);
        assert_eq!(ops[5], post);
        assert_eq!(ops[6], Close);
    }

    #[test]
    fn copy_source_tail_and_positions_pool_each_force_rt_ordering() {
        use crate::host::pix_test_support::MockListPixOp;
        // The compacted destination is smaller than the source. Both
        // positions ranges must remain tracked across a disjoint copy.
        for incoming in [(190, 210), (300, 310), (410, 420), (510, 520)] {
            let (mut list, log) = mock_deferred_host_list!();
            list.compute_list = true;
            begin_rt(&list, false, [(100, 200), (300, 320), (400, 420), (500, 520)].into_iter());
            begin_rt(&list, false, [(1, 10)].into_iter());
            begin_rt(&list, false, [incoming].into_iter());
            list.close();
            let ops = log.ops.lock().unwrap();
            assert_eq!(ops.len(), 5);
            assert_eq!(ops[1], MockListPixOp::Global(rt_post_global(true)));
            assert_eq!(ops[3], ops[1]);
            assert_eq!(ops[4], MockListPixOp::Close);
        }
    }

    #[test]
    fn deferred_rt_precedes_draw_dispatch_and_intervening_barriers_once() {
        use crate::host::pix_test_support::MockListPixOp;
        for consumer in [flush, sync_wait] {
            let (list, log) = mock_deferred_host_list!();
            begin_rt(&list, true, [(10, 20)].into_iter());
            consumer(&list);
            assert_eq!(log.ops.lock().unwrap()[1], MockListPixOp::Global(rt_post_global(false)));
            let n = log.ops.lock().unwrap().len();
            flush(&list);
            assert_eq!(log.ops.lock().unwrap().len(), n);
            log.assert_no_failures();
        }
    }

    #[test]
    fn records_in_counts_every_barrier_and_an_unread_group_as_one() {
        let record = 0u64;
        let group = |count, some: bool| Group {
            kind: GROUP_BUFFER,
            count,
            records: if some { std::ptr::from_ref(&record).cast() } else { std::ptr::null() },
        };
        let groups = [group(3, true), group(7, true), group(5, false), group(MOST_RECORDS + 1, true), group(0, true)];
        assert_eq!(records_in(5, groups.as_ptr().cast()), 3 + 7 + 1 + 1 + 1);
        assert_eq!(records_in(0, groups.as_ptr().cast()), 0);
        assert_eq!(records_in(3, std::ptr::null()), 1);
        assert_eq!(records_in(MOST_GROUPS + 1, groups.as_ptr().cast()), 1);
    }

    fn texture_record(resource: usize, layout: [u32; 2]) -> TextureRecord {
        TextureRecord {
            sync: [SYNC_ALL; 2],
            access: [ACCESS_COMMON; 2],
            layout,
            resource,
            sub: WHOLE,
            flags: 0,
            _pad: 0,
        }
    }

    /// Groups of the most barriers each is read for, up to the most groups.
    #[test]
    fn a_call_of_the_most_barriers_is_recorded_in_parts_that_each_fit_a_list() {
        use crate::host::pix_test_support::MockListPixOp;
        let (limit, most, _) = crate::list::TEST_LIMITS;
        let buffer_records = vec![
            BufferRecord {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
                resource: 0, offset: 0, size: u64::MAX,
            };
            MOST_RECORDS as usize
        ];
        // (No resource: read and refused, so that no device is needed.)
        let texture_records = vec![texture_record(0, [LAYOUT_COMMON; 2]); MOST_RECORDS as usize];
        let buffers = Group { kind: GROUP_BUFFER, count: MOST_RECORDS, records: buffer_records.as_ptr().cast() };
        let textures = Group { kind: GROUP_TEXTURE, count: MOST_RECORDS, records: texture_records.as_ptr().cast() };
        for (groups, texture_groups) in [
            (vec![buffers], 0),
            (vec![textures], 1),
            (vec![buffers, textures], 1),
            (vec![textures; MOST_GROUPS as usize], MOST_GROUPS),
        ] {
            let count = groups.len() as u32;
            let groups = groups.as_ptr().cast();
            assert_eq!(records_in(count, groups), count * MOST_RECORDS);
            let (list, log) = crate::host::pix_test_support::mock_host_list();
            let mut parts = Vec::new();
            title_groups_in_parts(count, groups, most, |units| {
                parts.push(units);
                Some(&list)
            });
            assert_eq!(parts[0], 1, "the full barrier");
            assert_eq!(parts[1..].iter().sum::<u32>(), texture_groups * MOST_RECORDS, "each texture charged");
            assert!(parts.iter().all(|&units| units <= most));
            // Also behind a list that has room for no more.
            let lists = crate::list::lists_of(limit - 1, parts);
            assert!(lists.iter().all(|&units| units < limit), "{lists:?}");
            list.close();
            log.assert_no_failures();
            assert_eq!(*log.ops.lock().unwrap(), [MockListPixOp::Global(FULL), MockListPixOp::Close]);
        }
    }

    #[test]
    fn a_call_in_parts_lets_textures_go_first_and_keeps_each_ones_order() {
        const READ: u32 = LAYOUT_SHADER_RESOURCE;
        let one = [
            texture_record(1, [LAYOUT_UNDEFINED, READ]),
            texture_record(2, [READ, LAYOUT_UNDEFINED]),
            // Taken into use by the call and let go again: stays behind its first entry.
            texture_record(1, [READ, LAYOUT_UNDEFINED]),
        ];
        // Let go and taken into use again.
        let two = [texture_record(3, [READ, LAYOUT_UNDEFINED]), texture_record(3, [LAYOUT_UNDEFINED, READ])];
        let group = |records: &[TextureRecord]| Group {
            kind: GROUP_TEXTURE,
            count: records.len() as u32,
            records: records.as_ptr().cast(),
        };
        let unread = Group { kind: GROUP_TEXTURE, count: MOST_RECORDS + 1, records: one.as_ptr().cast() };
        let groups = [group(&one), unread, group(&two)];
        let order: Vec<_> =
            textures_in(3, groups.as_ptr().cast()).iter().map(|r| (r.resource, r.layout[1] == LAYOUT_UNDEFINED)).collect();
        assert_eq!(order, [(2, true), (3, true), (1, false), (1, true), (3, false)]);
        assert!(textures_in(1, std::ptr::null()).is_empty());
        assert!(textures_in(MOST_GROUPS + 1, groups.as_ptr().cast()).is_empty());
    }

    #[test]
    fn title_groups_flushes_pending_rt_and_emits_immediately() {
        use crate::host::pix_test_support::MockListPixOp;
        let (list, log) = mock_deferred_host_list!();
        let buffer = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING | SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE],
            resource: 0, offset: 0, size: u64::MAX,
        };
        let group = Group { kind: GROUP_BUFFER, count: 1, records: std::ptr::from_ref(&buffer).cast() };
        begin_rt(&list, false, [(10, 20)].into_iter());
        assert_eq!(log.ops.lock().unwrap().len(), 1);
        title_groups(&list, 1, std::ptr::from_ref(&group).cast());
        list.close();
        log.assert_no_failures();
        let ops = log.ops.lock().unwrap();
        assert_eq!(ops.len(), 4);
        assert_eq!(ops[1], MockListPixOp::Global(rt_post_global(false)));
        assert_eq!(ops[2], MockListPixOp::Global(Global { sync: buffer.sync, access: buffer.access }));
        assert_eq!(ops[3], MockListPixOp::Close);
    }

    #[test]
    fn pending_clear_discards_unemitted_rt_batch() {
        use crate::host::pix_test_support::MockListPixOp;
        let (list, log) = mock_deferred_host_list!();
        begin_rt(&list, false, [(10, 20)].into_iter());
        assert_eq!(log.ops.lock().unwrap().len(), 1);
        list.pending_barriers.clear();
        flush(&list);
        list.close();
        log.assert_no_failures();
        assert_eq!(log.ops.lock().unwrap().last(), Some(&MockListPixOp::Close));
        assert_eq!(log.ops.lock().unwrap().len(), 2);
    }

    #[test]
    fn depth_ranges_visit_only_covered_mips_slices_and_planes() {
        let indices = |sub| {
            let mut out = Vec::new();
            for_subresources([3, 2, 2], sub, |i| out.push(i));
            out
        };
        assert_eq!(indices(WHOLE), (0..12).collect::<Vec<_>>());
        assert_eq!(indices([8, 0, 0, 0, 0, 0]), [8]);
        assert_eq!(indices([1, u32::MAX, 1, 1, 0, 2]), [4, 5, 10, 11]);
        assert_eq!(indices([0, 1, 0, 2, 1, 1]), [6, 9]);
        assert!(indices([12, 0, 0, 0, 0, 0]).is_empty());
    }

    #[test]
    fn depth_shader_reads_bridge_only_distinct_generic_layouts_per_plane() {
        let copy = crate::resource::copyback_tests::host_texture();
        let direct = made_in(state_layout(0x20 | 0x80), false);
        let shader = made_in(state_layout(0x80), false);
        assert_eq!((direct, shader), (LAYOUT_DIRECT_GENERIC_READ, LAYOUT_GENERIC_READ));
        for (index, (from, to)) in [(0, (direct, shader)), (1, (shader, direct))] {
            let b = read_bridge(&copy.texture, index, from, to, (SYNC_NONE, ACCESS_NO_ACCESS)).expect("distinct read layouts");
            assert_eq!(b.layout, [from, to]);
            assert_eq!(b.sub, [index, 0, 0, 0, 0, 0]);
            assert_eq!(b.sync, [SYNC_ALL; 2]);
            assert_eq!(b.access, [ACCESS_COMMON; 2]);
            let narrow = (SYNC_COMPUTE_SHADING | SYNC_COPY, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE);
            let b = read_bridge(&copy.texture, index, from, to, narrow).unwrap();
            assert_eq!((b.sync[1], b.access[1]), narrow);
            assert!(read_bridge(&copy.texture, index, from, from, (SYNC_NONE, ACCESS_NO_ACCESS)).is_none());
            assert!(read_bridge(&copy.texture, index, LAYOUT_UNDEFINED, to, (SYNC_NONE, ACCESS_NO_ACCESS)).is_none());
        }
    }

    #[test]
    fn stated_batch_keeps_copy_indices_and_last_layout_in_recorded_order() {
        let (list, _) = crate::host::pix_test_support::mock_host_list();
        let copies = [crate::resource::copyback_tests::host_texture(), crate::resource::copyback_tests::host_texture()];
        let mut textures = [ranged(2, WHOLE, 0, 8, 0), ranged(1, WHOLE, 0, 3, 0), tex(2, 0, 8, 7, 0)];
        let says = [(1, true, false), (0, true, true), (1, false, true)];
        list.stated_batch(&copies, &mut textures, &says, &mut Vec::new());
        assert_eq!(list.layout_now(&copies[0]), Some(3));
        assert_eq!(list.layout_now(&copies[1]), Some(7));
        assert_eq!(copies[1].layout_of(0), Some(0), "submission has not run yet");
        assert_eq!(list.alias_write_epoch(&copies[0], &copies[1]).1, 1);
    }

    fn buffer(sync: [u32; 2], access: [u32; 2]) -> BufferRecord {
        BufferRecord { sync, access, resource: 0, offset: 0, size: u64::MAX }
    }

    fn buffers(entries: &[BufferRecord]) -> Group {
        Group { kind: GROUP_BUFFER, count: entries.len() as u32, records: entries.as_ptr().cast() }
    }

    fn title_buffer_at(bytes: &mut [u8]) -> windows::core::IUnknown {
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::DXGI_SAMPLE_DESC};
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: bytes.len() as u64, Height: 1,
            DepthOrArraySize: 1, MipLevels: 1, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default()
        };
        let mut raw = std::ptr::null();
        assert_eq!(crate::resource::create_at_address(
            std::ptr::null(), bytes.as_mut_ptr() as u64, std::ptr::from_ref(&desc).cast(),
            0, std::ptr::null(), &crate::resource::PAGEABLE_IIDS[0], &mut raw,
        ), crate::object::S_OK);
        // SAFETY: the successful creation returned one owned reference.
        // Both tests keep the title storage alive until all resources drop.
        unsafe { windows::core::IUnknown::from_raw(raw.cast_mut().cast()) }
    }

    fn assert_global_copy_barrier(entry: BufferRecord) {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
        let (list, log) = mock_host_list();
        let group = buffers(std::slice::from_ref(&entry));
        title_groups(&list, 1, std::ptr::from_ref(&group).cast());
        list.close();
        log.assert_no_failures();
        assert_eq!(*log.ops.lock().unwrap(), [
            MockListPixOp::Global(Global { sync: [SYNC_COPY; 2], access: [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE] }),
            MockListPixOp::Close,
        ]);
    }

    #[test]
    fn enclosing_barrier_stays_global_with_nested_or_partially_overlapping_mirrors() {
        let mut bytes = vec![0u8; 8192];
        let start = bytes.as_ptr() as u64;
        let outer = title_buffer_at(&mut bytes[1024..5120]);
        let resource = outer.as_raw() as usize;
        let entry = BufferRecord { resource, ..buffer([SYNC_COPY; 2], [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE]) };
        crate::shadow::install_test_mirror(start + 1024, resource);
        assert!(exclusive_buffer(entry).is_ok());
        for range in [2048..3072, 0..2048, 4096..6144, 1024..2048] {
            let address = start + range.start as u64;
            let other = title_buffer_at(&mut bytes[range]);
            crate::shadow::install_test_mirror(address, other.as_raw() as usize);
            assert!(matches!(exclusive_buffer(entry), Err(Fallback::RebindSpan)));
            assert_global_copy_barrier(entry);
            drop(other);
            assert!(exclusive_buffer(entry).is_ok());
        }
    }

    #[test]
    fn title_barrier_does_not_materialize_an_unused_registered_buffer() {
        let mut bytes = vec![0u8; 4096];
        let start = bytes.as_ptr() as u64;
        let object = title_buffer_at(&mut bytes);
        let resource = object.as_raw() as usize;
        let entry = BufferRecord { resource, ..buffer([SYNC_COPY; 2], [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE]) };
        assert!(!crate::shadow::test_has_copy(start, resource));
        assert_global_copy_barrier(entry);
        assert!(!crate::shadow::test_has_copy(start, resource));
        crate::shadow::install_test_mirror(start, resource);
        assert!(exclusive_buffer(entry).is_ok());
    }

    #[test]
    fn exclusive_buffer_keeps_the_access_pair_and_rejects_ambiguous_backings() {
        let mut r = buffer([SYNC_COPY, SYNC_COMPUTE_SHADING], [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE]);
        let records = [r, r];
        let group = buffers(&records);
        let mut batch = Read::default();
        read(1, std::ptr::from_ref(&group).cast(), &mut batch, false);
        assert_eq!(batch.candidates.len(), 2);
        let (list, _) = crate::host::pix_test_support::mock_host_list();
        prepare_buffers(&list, &mut batch);
        assert!(batch.buffers.is_empty());
        assert_eq!(batch.kept.len(), 2);
        assert_eq!(buffer_scope(r), Err(Fallback::Unknown));
        r.resource = 0x10000; // opaque identity for the scope test, never dereferenced
        assert_eq!(buffer_scope(r), Ok(Global { sync: r.sync, access: r.access }));
        assert!(valid_buffer_range(r, 64));
        assert!(valid_buffer_range(BufferRecord { offset: 4, size: 60, ..r }, 64));
        for (offset, size) in [(0, 0), (1, u64::MAX), (4, 61), (u64::MAX, 1)] {
            assert!(!valid_buffer_range(BufferRecord { offset, size, ..r }, 64));
        }
        let committed = check_backing(false, false, false, false, false);
        assert_eq!(committed, Ok(()));
        assert!(uav_backing(committed, false));
        assert!(!uav_backing(committed, true));
        for (index, reason) in [Fallback::Heapfeed, Fallback::Pieces, Fallback::RebindWindow,
            Fallback::Carded, Fallback::Poolheap].into_iter().enumerate()
        {
            let mut cases = [false; 5];
            cases[index] = true;
            let [fed, pieces, dynamic, carded, pooled] = cases;
            let backing = check_backing(fed, pieces, dynamic, carded, pooled);
            assert_eq!(backing, Err(reason));
            assert!(!uav_backing(backing, false));
        }
        let split = windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT.0 as u32;
        for side in 0..2 {
            let mut half = r;
            half.sync[side] = split;
            assert_eq!(buffer_scope(half), Err(Fallback::Split));
        }
        let all = BufferRecord { sync: [SYNC_ALL | SYNC_COPY; 2], access: [ACCESS_COMMON; 2], ..r };
        assert_eq!(buffer_scope(all).unwrap().sync, [SYNC_ALL; 2]);
        r.access[0] = ACCESS_DEPTH_STENCIL_WRITE;
        assert_eq!(buffer_scope(r), Err(Fallback::Scope));
        r.access[0] = 0x4000_0000;
        assert_eq!(buffer_scope(r), Err(Fallback::Unknown));
    }

    #[test]
    fn indirect_reads_include_compute_only_when_over_can_read() {
        let original = Global {
            sync: [SYNC_COPY, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_COPY_DEST, ACCESS_INDIRECT_ARGUMENT],
        };
        let mut g = original;
        normalize_indirect_reads(&mut g, false);
        assert_eq!(g, original);
        normalize_indirect_reads(&mut g, true);
        assert_eq!(g.sync[1], SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING);
        assert_eq!(g.access[1], ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE);
    }

    #[test]
    fn buffer_scopes_merge_reads_but_preserve_exclusive_access() {
        let a = Global { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE] };
        let b = Global { sync: [SYNC_COPY, SYNC_COMPUTE_SHADING], access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE] };
        assert_eq!(merge_scope(a, b), Some(Global {
            sync: [SYNC_ALL, SYNC_COPY | SYNC_COMPUTE_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE | ACCESS_SHADER_RESOURCE],
        }));
        for access in [1, 2, 4, ACCESS_SHADER_RESOURCE, ACCESS_INDIRECT_ARGUMENT, ACCESS_COPY_SOURCE,
            ACCESS_COPY_DEST, ACCESS_STREAM_OUTPUT, ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS] {
            assert!(buffer_access(Global { sync: [SYNC_ALL; 2], access: [access; 2] }));
        }
        assert!(!buffer_access(Global { sync: [SYNC_COPY; 2], access: [ACCESS_STREAM_OUTPUT; 2] }));
        for access in [ACCESS_NO_ACCESS, ACCESS_COMMON, ACCESS_STREAM_OUTPUT, ACCESS_UNORDERED_ACCESS] {
            let other = Global { sync: [SYNC_ALL; 2], access: [access, ACCESS_COPY_SOURCE] };
            assert!(buffer_access(other));
            if access == ACCESS_NO_ACCESS {
                assert_eq!(merge_scope(a, other), None);
            } else {
                assert_eq!(merge_scope(a, other).unwrap().access, [ACCESS_COMMON, ACCESS_COPY_SOURCE]);
            }
        }
        assert!(!buffer_access(Global { sync: [SYNC_NONE, SYNC_ALL], access: [ACCESS_NO_ACCESS, ACCESS_COPY_DEST] }));
    }

    /// Run alone with LARP_D3D12_DEBUG=1 and Windows Graphics Tools.
    /// Set LARP_HOST_RAM_FLOOR_MB=67108864 to exercise single-copy mirrors
    /// above the slab limit even on hosts with room for a second GPU copy.
    #[test]
    #[ignore = "requires D3D12 enhanced barriers and the debug layer"]
    fn mixed_title_buffers_on_hardware() {
        use crate::{object::S_OK, resource};
        use std::ptr::{from_ref, null};
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
        let Some(host) = crate::host::host() else {
            eprintln!("skipping: no supported host");
            return;
        };
        let queue = host.device.cast::<ID3D12InfoQueue>().expect("enable LARP_D3D12_DEBUG=1");
        let list = host.new_list().expect("direct list");
        // SAFETY: this test runs alone and owns the recording list.
        unsafe { queue.ClearStoredMessages() };
        let props = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default()
        };
        let iid = &resource::PAGEABLE_IIDS[0];
        let desc = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: 2 << 20, Height: 1,
            DepthOrArraySize: 1, MipLevels: 1, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default()
        };
        let heap_desc = D3D12_HEAP_DESC { SizeInBytes: desc.Width + 65536, Properties: props, ..Default::default() };
        let mut heap = null();
        let mut placed = null();
        let mut committed = null();
        let mut addressed = null();
        let mut texture = null();
        let mut storage = vec![0u8; desc.Width as usize];
        assert_eq!(resource::create_heap(null(), from_ref(&heap_desc).cast(), iid, &mut heap), S_OK);
        assert_eq!(resource::create_placed(null(), heap, 65536, from_ref(&desc).cast(), 0, null(), iid, &mut placed), S_OK);
        assert_eq!(resource::create_committed(null(), from_ref(&props).cast(), 0, from_ref(&desc).cast(),
            0, null(), iid, &mut committed), S_OK);
        assert_eq!(resource::create_at_address(null(), storage.as_mut_ptr() as u64, from_ref(&desc).cast(),
            0, null(), iid, &mut addressed), S_OK);
        let tex = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 64, Height: 32, DepthOrArraySize: 1,
            MipLevels: 1, Format: DXGI_FORMAT_R8G8B8A8_UNORM, SampleDesc: desc.SampleDesc, ..Default::default()
        };
        assert_eq!(resource::create_committed(null(), from_ref(&props).cast(), 0, from_ref(&tex).cast(),
            0, null(), iid, &mut texture), S_OK);
        // Model a single mirror registered for the whole heap. The placed
        // object still reports its shorter range starting one page into it.
        let (at, len) = resource::buffer_bytes(placed).expect("placed buffer");
        let heap_start = (at as u64).checked_sub(65536).expect("placement offset");
        crate::shadow::unregister(placed as usize, at as u64);
        crate::shadow::register(heap as usize, heap_start, heap_desc.SizeInBytes);
        // A barrier may only name a backing materialized by an earlier bind.
        for object in [committed, addressed] {
            let (ptr, bytes) = resource::buffer_bytes(object).expect("title buffer");
            crate::shadow::find(ptr as u64, bytes).expect("existing mirror");
        }
        let mirror = crate::shadow::find(at as u64, len).expect("enclosing mirror");
        assert_eq!(mirror.span(), (heap_start, heap_desc.SizeInBytes));
        let base = buffer([SYNC_COPY, SYNC_COPY], [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE]);
        let entries = [committed, addressed, placed].map(|r| BufferRecord { resource: r as usize, offset: 64, size: 512, ..base });
        let extra = [BufferRecord { sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE], ..entries[2] }, base];
        let t = TextureRecord { sync: [SYNC_ALL, SYNC_COPY], access: [ACCESS_COMMON, ACCESS_COPY_DEST],
            layout: [LAYOUT_COMMON, LAYOUT_COPY_DEST], resource: texture as usize, sub: WHOLE, flags: 0, _pad: 0 };
        let groups = [buffers(&entries), Group { kind: GROUP_TEXTURE, count: 1, records: from_ref(&t).cast() }, buffers(&extra)];
        let mut batch = Read { direct: true, ..Default::default() };
        read(3, groups.as_ptr().cast(), &mut batch, false);
        prepare_buffers(&list, &mut batch);
        assert_eq!(batch.textures.len(), 1);
        if narrow_buffers() && matches!(exclusive_buffer(entries[2]), Err(Fallback::Carded)) {
            assert_eq!((batch.buffers.len(), batch.kept.len()), (2, 3));
            eprintln!("enclosing carded mirror stays global");
        } else if narrow_buffers() {
            for r in entries {
                exclusive_buffer(r).expect("exclusive backing");
            }
            assert_eq!((batch.buffers.len(), batch.kept.len()), (3, 1));
            assert_eq!(batch.buffers[2].AccessAfter.0 as u32, ACCESS_COPY_SOURCE | ACCESS_SHADER_RESOURCE);
            assert_eq!(batch.buffers[2].SyncAfter.0 as u32, SYNC_COPY | SYNC_COMPUTE_SHADING);
        } else {
            assert_eq!((batch.buffers.len(), batch.kept.len()), (0, 5));
        }
        title_groups(&list, 3, groups.as_ptr().cast());
        if narrow_buffers() {
            let back = TextureRecord { sync: [SYNC_COPY, SYNC_ALL], access: [ACCESS_COPY_DEST, ACCESS_COMMON],
                layout: [LAYOUT_COPY_DEST, LAYOUT_COMMON], ..t };
            taken_title_groups(&list, addressed, back);
        }
        let (ptr, len) = resource::buffer_bytes(committed).expect("committed buffer");
        for grids in [false, true] {
            crate::shadow::unregister(committed as usize, ptr as u64);
            let feed = crate::shadow::Shadow::register_barrier_feed(committed as usize, ptr as u64, len, grids);
            assert!(feed.fed() && feed.has_grids() == grids);
            let group = buffers(std::slice::from_ref(&entries[0]));
            let mut feed_batch = Read { direct: true, ..Default::default() };
            read(1, std::ptr::from_ref(&group).cast(), &mut feed_batch, false);
            prepare_buffers(&list, &mut feed_batch);
            let narrowed_feed = narrow_buffers() && (!grids || narrow_fed_barriers());
            assert_eq!(feed_batch.buffers.len(), usize::from(narrowed_feed));
            if let Some(barrier) = feed_batch.buffers.first() {
                assert_eq!(barrier.pResource.as_ref(), Some(&feed.buffer));
            }
            if grids {
                if narrow_fed_barriers() {
                    assert!(exclusive_buffer(entries[0]).is_ok());
                } else {
                    assert!(matches!(exclusive_buffer(entries[0]), Err(Fallback::Heapfeed)));
                }
            }
            title_groups(&list, 1, std::ptr::from_ref(&group).cast());
        }
        // SAFETY: close once without submitting. No other test records on this device.
        unsafe {
            let closed = list.list.Close();
            assert_eq!(queue.GetNumStoredMessages(), 0, "unexpected debug layer messages");
            closed.expect("valid mixed barrier");
        }
        eprintln!("mixed title groups: {} buffers, {} globals before coalescing, 1 texture, zero debug messages",
            batch.buffers.len(), batch.kept.len());
        crate::shadow::unregister(heap as usize, heap_start);
        for raw in [texture, addressed, committed, placed, heap] {
            // SAFETY: each successful creation handed the test one owned reference.
            drop(unsafe { windows::core::IUnknown::from_raw(raw.cast_mut().cast()) });
        }
    }

    fn taken_title_groups(list: &HostList, addressed: crate::object::This, texture: TextureRecord) {
        use crate::{regions, shadow};
        let (ptr, len) = crate::resource::buffer_bytes(addressed).expect("addressed buffer");
        let start = ptr as u64;
        let resource = addressed as usize;
        let srv = BufferRecord { resource, ..buffer([SYNC_COMPUTE_SHADING; 2],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE]) };
        // A pre-existing mirror does not become a taken copy when ownership changes.
        let mirror = shadow::find(start, len).expect("original mirror");
        assert!(!mirror.taken());
        assert!(regions::take(start as usize, len as usize));
        assert!(matches!(exclusive_buffer(srv), Err(Fallback::RebindTaken)));
        assert!(regions::untake(start as usize).is_some());
        shadow::unregister(resource, start);
        shadow::register_taken_for_test(resource, start, len);
        let copy = shadow::find(start, len).expect("taken backing");
        assert!(copy.taken() && copy.owned() && !crate::poolheap::pooled(&copy.buffer));
        assert_ne!(copy.buffer, mirror.buffer);
        let indirect = BufferRecord { resource, ..buffer([SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT]) };
        for (entry, count) in [(srv, 1), (indirect, 2)] {
            let groups = [buffers(std::slice::from_ref(&entry)), Group { kind: GROUP_TEXTURE, count: 1,
                records: std::ptr::from_ref(&texture).cast() }];
            let mut batch = Read { direct: true, ..Default::default() };
            read(count, groups.as_ptr().cast(), &mut batch, false);
            prepare_buffers(list, &mut batch);
            assert_eq!((batch.kept.len(), batch.buffers.len(), batch.textures.len()), (0, 1, count as usize - 1));
            let barrier = &batch.buffers[0];
            assert_eq!(barrier.pResource.as_ref(), Some(&copy.buffer));
            assert_eq!(barrier.AccessBefore.0 as u32, ACCESS_UNORDERED_ACCESS);
            assert_eq!(barrier.AccessAfter.0 as u32 & entry.access[1], entry.access[1]);
            title_groups(list, count, groups.as_ptr().cast());
        }
        crate::wcheap::released(start as usize, 0);
        eprintln!("taken buffer: UAV to SRV and UAV to indirect with texture");
    }

    #[test]
    fn copy_directions_are_separate_and_self_copy_changes_direction_once() {
        let (src, dst) = copy_scopes(Wait::CopyBefore, false).unwrap();
        assert_eq!(src.access, [ACCESS_COMMON, ACCESS_COPY_SOURCE]);
        assert_eq!(dst.unwrap().access, [ACCESS_COMMON, ACCESS_COPY_DEST]);
        assert_eq!(copy_scopes(Wait::CopyBefore, true), Some((src, None)));
        assert_eq!(copy_scopes(Wait::CopyBetween, true), Some((Wait::CopyBetween.global(), None)));
        let (src, dst) = copy_scopes(Wait::CopyAfter, false).unwrap();
        assert_eq!(src.access, [ACCESS_COPY_SOURCE, ACCESS_COMMON]);
        assert_eq!(dst.unwrap().access, [ACCESS_COPY_DEST, ACCESS_COMMON]);
        assert_eq!(copy_scopes(Wait::CopyAfter, true), Some((dst.unwrap(), None)));
        assert_eq!(slab_policy(true, false), Err(Fallback::Disabled));
        assert_eq!(slab_policy(false, false), Ok(()));
        assert_eq!(slab_policy(true, true), Ok(()));
    }

    /// Run alone: the physical-page provider and the pool reservation last for the process.
    #[test]
    #[ignore = "requires LARP_D3D12_DEBUG=1, LARP_ALIAS_SHARE=1 and a direct enhanced-barrier list"]
    fn slab_copy_and_pool_on_hardware() {
        use crate::{regions, resource, shadow};
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::DXGI_SAMPLE_DESC};
        let Some(host) = crate::host::host() else {
            eprintln!("skipping: no supported host");
            return;
        };
        // Host submission drains the info queue, so listen across recording and execution.
        let debug = scope_hardware_test::Callback::strict(host).expect("enable LARP_D3D12_DEBUG=1");
        let list = host.new_list().expect("direct list");
        assert!(list.is_direct);
        const PAGE: usize = 65536;
        let mut storage = vec![0u8; 4 * PAGE];
        let base = (storage.as_mut_ptr() as usize).next_multiple_of(PAGE);
        let pool = base + 2 * PAGE;
        let (kind, flags, protect) = regions::POOL;
        regions::reserved(pool, PAGE, kind, flags, protect, true);
        regions::mapped_pages_from(|from, _, pages| {
            pages.push((from, [1, 0]));
            true
        });
        let make = |start: usize| {
            let desc = D3D12_RESOURCE_DESC1 {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: PAGE as u64, Height: 1,
                DepthOrArraySize: 1, MipLevels: 1, Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default()
            };
            let mut raw = std::ptr::null();
            assert_eq!(resource::create_at_address(std::ptr::null(), start as u64, std::ptr::from_ref(&desc).cast(),
                0, std::ptr::null(), &resource::PAGEABLE_IIDS[0], &mut raw), crate::object::S_OK);
            if start == pool {
                // A null title device skips automatic pool membership.
                crate::poolheap::member(raw as usize, start, start + PAGE,
                    crate::poolheap::buffer_desc(desc.Width), Box::default());
            } else {
                shadow::unregister(raw as usize, start as u64);
                shadow::register_taken_for_test(raw as usize, start as u64, desc.Width);
            }
            let copy = shadow::find(start as u64, desc.Width).expect("owned backing");
            (raw, copy)
        };
        let (a, src) = make(base);
        let (b, dst) = make(base + PAGE);
        let (c, alias) = make(pool);
        assert!(alias.aliased_pool() && !alias.in_slab());
        let mut entry = buffer([SYNC_COMPUTE_SHADING; 2], [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE]);
        entry.resource = c as usize;
        assert!(matches!(exclusive_buffer(entry), Err(Fallback::Poolheap)));
        let enabled = narrow_buffers() && narrow_ownedslab();
        for copy in [&src, &dst] {
            assert!(copy.in_slab() && !copy.aliased_pool() && crate::poolheap::pooled(&copy.buffer));
        }
        #[cfg(feature = "diagnostics")]
        let before = stats::buffer_counts();
        entry.resource = a as usize;
        for (sync, access) in [(SYNC_COMPUTE_SHADING, ACCESS_SHADER_RESOURCE), (SYNC_EXECUTE_INDIRECT, ACCESS_INDIRECT_ARGUMENT)] {
            entry.sync[1] = sync;
            entry.access[1] = access;
            let group = buffers(std::slice::from_ref(&entry));
            let mut batch = Read { direct: true, ..Default::default() };
            read(1, std::ptr::from_ref(&group).cast(), &mut batch, false);
            prepare_buffers(&list, &mut batch);
            assert_eq!((batch.buffers.len(), batch.kept.len()), (usize::from(enabled), usize::from(!enabled)));
            title_groups(&list, 1, std::ptr::from_ref(&group).cast());
        }
        let conflict = [entry, BufferRecord { sync: [SYNC_ALL, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_DEST], ..entry }];
        let group = buffers(&conflict);
        let mut batch = Read { direct: true, ..Default::default() };
        read(1, std::ptr::from_ref(&group).cast(), &mut batch, false);
        prepare_buffers(&list, &mut batch);
        if enabled {
            assert_eq!(batch.buffers.len(), 1);
            assert!(batch.kept.is_empty());
            assert_eq!(batch.buffers[0].AccessAfter.0 as u32, ACCESS_COMMON);
        }
        title_groups(&list, 1, std::ptr::from_ref(&group).cast());
        for _ in 0..2 {
            let batched = if list.pending_barriers.batch_copies() {
                let sides = owned_pair([CopySide::whole(src.buffer.as_raw() as usize),
                    CopySide::whole(dst.buffer.as_raw() as usize)], &src, &dst);
                assert_eq!(sides[0].target.is_some(), enabled);
                before_copy(&list, Some(sides))
            } else {
                copy_buffers(&list, Wait::CopyBefore, &src, &dst);
                false
            };
            // SAFETY: disjoint live page buffers retained for synchronous submission.
            unsafe { list.list.CopyBufferRegion(&dst.buffer, 0, &src.buffer, 0, PAGE as u64) };
            if !batched {
                copy_buffers(&list, Wait::CopyAfter, &src, &dst);
            }
        }
        flush_work(&list);
        for common in [false, true] {
            if common {
                record_buffer_wait(&list, Wait::CopyBefore, &[&src.buffer, &dst.buffer]);
            } else {
                copy_buffers(&list, Wait::CopyBefore, &src, &dst);
            }
            // SAFETY: disjoint live page buffers retained until synchronous execution completes.
            unsafe { list.list.CopyBufferRegion(&dst.buffer, 0, &src.buffer, 0, PAGE as u64) };
            copy_buffers(&list, Wait::CopyAfter, &src, &dst);
        }
        let through = host.uav_buffer(crate::hostmem::Pool::Bind, PAGE as u64).expect("transient buffer");
        copy_buffers(&list, Wait::CopyBefore, &src, &src);
        // SAFETY: the live page buffers cover both copies and outlive synchronous submission.
        unsafe {
            list.list.CopyBufferRegion(&through, 0, &src.buffer, 0, PAGE as u64);
            list.list.ResourceBarrier(&[crate::host::transition(
                &through, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            copy_buffers(&list, Wait::CopyBetween, &src, &src);
            list.list.CopyBufferRegion(&src.buffer, 0, &through, 0, PAGE as u64);
        }
        copy_buffers(&list, Wait::CopyAfter, &src, &src);
        list.close();
        host.execute(&[&list]);
        // SAFETY: synchronous submission returned and the device is live.
        unsafe { host.device.GetDeviceRemovedReason() }.expect("submission completed");
        debug.assert_no_warnings();
        #[cfg(feature = "diagnostics")]
        {
            let after = stats::buffer_counts();
            let delta: [u64; 3] = std::array::from_fn(|i| after[i] - before[i]);
            assert_eq!(delta, if enabled { [8, 10, 0] } else { [0, 0, 10] });
        }
        eprintln!("direct slab barriers: narrowed={enabled}, pool global");
        for start in [base, base + PAGE] {
            crate::wcheap::released(start, 0);
        }
        for raw in [a, b, c] {
            // SAFETY: each successful creation handed the test one owned reference.
            drop(unsafe { windows::core::IUnknown::from_raw(raw.cast_mut().cast()) });
        }
    }

    #[test]
    #[ignore = "requires a hardware device, debug layer and a private registry"]
    fn mixed_copy_waits_on_hardware() {
        use windows::Win32::Graphics::{Direct3D12::*, Dxgi::Common::*};
        let Some(host) = crate::host::host() else {
            eprintln!("skipping: no supported host");
            return;
        };
        let debug = scope_hardware_test::Callback::strict(host).expect("enable LARP_D3D12_DEBUG=1");
        let list = host.new_list().expect("direct list");
        let base = 0x5773_0000_0000;
        crate::shadow::register_taken_for_test(1, base, 65536);
        let copy = crate::shadow::find(base, 65536).unwrap();
        let block = host.read_back_buffer(crate::hostmem::Pool::ReadBack, 4096).unwrap();
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: 16, Height: 16,
            DepthOrArraySize: 1, MipLevels: 1, Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: valid single-level texture descriptor and writable result slot.
        unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc,
            D3D12_RESOURCE_STATE_COMMON, None, &mut made) }.unwrap();
        let tex = made.unwrap();
        for site in [CopySite::FootprintUpload, CopySite::ReadBack, CopySite::IntoBlock] {
            let upload = matches!(site, CopySite::FootprintUpload);
            let (buffer, shadow) = if matches!(site, CopySite::IntoBlock) { (&block, None) }
                else { (&copy.buffer, Some(copy.as_ref())) };
            let mut sides = [CopySide::whole(buffer.as_raw() as usize), CopySide::whole(tex.as_raw() as usize)];
            if !upload { sides.swap(0, 1); }
            let access = if upload { ACCESS_COPY_DEST } else { ACCESS_COPY_SOURCE };
            let [enter, leave] = around(&tex, [0; 6], LAYOUT_COMMON, access);
            record_textures(&list.list, &[enter]);
            let layout = if upload { LAYOUT_COPY_DEST } else { LAYOUT_COPY_SOURCE };
            let finish = mixed_copy(&list, site, Some(sides), buffer, shadow, Some((&tex, 0, layout)));
            let targeted = if list.pending_barriers.batch_copies() {
                list.pending_barriers.work.as_ref().unwrap().copies.lock().unwrap()[0].target.is_some()
            } else { matches!(finish, CopyEnd::Mixed(_)) };
            let expected = narrow_buffers() && (matches!(site, CopySite::IntoBlock)
                || !copy.in_slab() || narrow_ownedslab());
            assert_eq!(targeted, expected);
            // SAFETY: the live resources outlast synchronous execution. The footprint
            // covers exactly one level and fits in both buffers.
            unsafe {
                let b = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(buffer),
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0, Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: desc.Format, Width: 16, Height: 16, Depth: 1, RowPitch: 256 }
                    } },
                };
                let t = D3D12_TEXTURE_COPY_LOCATION {
                    pResource: std::mem::transmute_copy(&tex),
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
                };
                let (src, dst) = if upload { (&b, &t) } else { (&t, &b) };
                list.list.CopyTextureRegion(dst, 0, 0, 0, src, None);
            }
            finish.finish(&list);
            flush_work(&list);
            record_textures(&list.list, &[leave]);
        }
        list.close();
        host.execute(&[&list]);
        debug.assert_no_warnings();
    }

    #[test]
    #[ignore = "requires debug layer and LARP_BATCH_COPY_BARRIERS=1"]
    fn batched_copies_on_hardware() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping: no supported host");
            return;
        };
        let debug = scope_hardware_test::Callback::strict(host).expect("enable LARP_D3D12_DEBUG=1");
        let list = host.new_list().expect("direct list");
        let work = list.pending_barriers.work.as_ref().expect("batching enabled");
        let buffers: [_; 4] = std::array::from_fn(|_| host.uav_buffer(crate::hostmem::Pool::Bind, 4096).unwrap());
        for pair in buffers.chunks_exact(2) {
            let side = |i: usize| {
                let mut side = CopySide::whole(pair[i].as_raw() as usize);
                if narrow_buffers() {
                    side.target = Some(pair[i].clone());
                }
                side
            };
            assert!(before_copy(&list, Some([side(0), side(1)])));
            // SAFETY: four distinct live buffers cover the copies through synchronous execution.
            unsafe { list.list.CopyBufferRegion(&pair[1], 0, &pair[0], 0, 4096) };
        }
        assert_eq!(work.copies.lock().unwrap().len(), 4);
        flush_work(&list);
        assert!(work.copies.lock().unwrap().is_empty());
        list.close();
        host.execute(&[&list]);
        // SAFETY: synchronous submission returned with the device live.
        unsafe { host.device.GetDeviceRemovedReason() }.expect("submission completed");
        debug.assert_no_warnings();
    }

    /// Run alone with LARP_D3D12_DEBUG=1 and Windows Graphics Tools.
    #[test]
    #[ignore = "requires D3D12 enhanced barriers and the debug layer"]
    fn narrowed_buffers_and_clamp_after_are_clean_on_hardware() {
        use windows::Win32::Graphics::Direct3D12::*;
        let Some(host) = crate::host::host() else {
            eprintln!("skipping: no supported host");
            return;
        };
        let queue = host.device.cast::<ID3D12InfoQueue>().expect("enable LARP_D3D12_DEBUG=1");
        let list = host.new_list().expect("direct list");
        let dst = list.indirect_scratch(4096).expect("UAV scratch");
        // SAFETY: live device queue, test runs alone.
        unsafe { queue.ClearStoredMessages() };
        record_with_buffers(&list.list7, &[], &[buffer_barrier(&dst, Global {
            sync: [SYNC_COPY, SYNC_COMPUTE_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_UNORDERED_ACCESS],
        })], &[]);
        clamp_after(&list, &dst);
        record_buffer_wait(&list, Wait::CopyBefore, &[&dst, &dst]);
        // SAFETY: close once without submitting. Read each message into
        // aligned storage of the size reported by the queue.
        unsafe {
            list.list.Close().expect("valid buffer barriers");
            for i in 0..queue.GetNumStoredMessages() {
                let mut len = 0;
                queue.GetMessage(i, None, &mut len).unwrap();
                let mut bytes = vec![0u64; len.div_ceil(8)];
                let msg = bytes.as_mut_ptr().cast::<D3D12_MESSAGE>();
                queue.GetMessage(i, Some(msg), &mut len).unwrap();
                assert!((*msg).Severity.0 > D3D12_MESSAGE_SEVERITY_WARNING.0,
                    "{:?}", std::ffi::CStr::from_ptr((*msg).pDescription.cast()));
            }
        }
    }

    #[test]
    fn pure_reads_after_full_skip_the_entire_barrier_call() {
        use crate::host::pix_test_support::{MockListPixOp::Global as MockGlobal, mock_host_list};
        let (list, log) = mock_host_list();
        let reads = [
            buffer([SYNC_COMPUTE_SHADING, 0x8], [ACCESS_SHADER_RESOURCE, 0x2]),
            buffer([0x8, SYNC_COPY], [0x1, ACCESS_COPY_SOURCE]),
            buffer([0x4, 0x10], [0x4, ACCESS_SHADER_RESOURCE]),
            buffer([0x8, 0x8], [0x1 | 0x2, 0x2 | ACCESS_SHADER_RESOURCE]),
        ];
        let groups = [buffers(&reads[..2]), buffers(&reads[2..])];
        let submit = || title_groups(&list, 2, groups.as_ptr().cast());
        // An earlier list could have made a write visible to only the first reader.
        assert!(!submit());
        sync_wait(&list);
        assert!(!submit());
        assert!(!submit());
        log.assert_no_failures();
        let ops = log.ops.lock().unwrap();
        assert_eq!(ops.len(), 5, "{ops:?}");
        assert!(ops[..4].iter().all(|op| matches!(op, MockGlobal(g) if *g != FULL)), "{ops:?}");
        assert_eq!(ops[4], MockGlobal(FULL));
    }

    #[test]
    fn buffer_writes_unknowns_and_split_halves_still_order_after_full() {
        use crate::host::pix_test_support::{MockListPixOp::Global as MockGlobal, mock_host_list};
        let (list, log) = mock_host_list();
        let check = |entry| {
            let entries = [entry];
            let group = buffers(&entries);
            sync_wait(&list);
            title_groups(&list, 1, std::ptr::from_ref(&group).cast());
            let ops = std::mem::take(&mut *log.ops.lock().unwrap());
            assert!(matches!(ops.as_slice(), [MockGlobal(full), MockGlobal(_)] if *full == FULL), "{:?}: {ops:?}", entries[0].access);
        };
        for access in [
            ACCESS_COMMON, ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS, ACCESS_COPY_DEST,
            ACCESS_RENDER_TARGET, ACCESS_DEPTH_STENCIL_WRITE, ACCESS_RTAS_WRITE, 0x100, 0x1000,
            ACCESS_SHADER_RESOURCE | ACCESS_UNORDERED_ACCESS, 0x4000_0000,
        ] {
            for pair in [[access, ACCESS_SHADER_RESOURCE], [ACCESS_SHADER_RESOURCE, access], [access, access]] {
                check(buffer([SYNC_ALL; 2], pair));
            }
        }
        let split = windows::Win32::Graphics::Direct3D12::D3D12_BARRIER_SYNC_SPLIT.0 as u32;
        for sync in [[SYNC_COPY, split], [split, SYNC_COMPUTE_SHADING], [0x4000, 0x100000]] {
            check(buffer(sync, [ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE]));
        }
        check(buffer([SYNC_COPY, SYNC_EXECUTE_INDIRECT], [ACCESS_COPY_SOURCE, ACCESS_INDIRECT_ARGUMENT]));
        log.assert_no_failures();
    }

    #[test]
    fn a_write_between_reads_and_full_ends_coverage() {
        let mut batch = Read::default();
        let entries = [
            buffer([0x8, SYNC_COPY], [0x1, ACCESS_COPY_SOURCE]),
            buffer([SYNC_COPY, SYNC_COMPUTE_SHADING], [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE]),
        ];
        let group = buffers(&entries);
        read(1, std::ptr::from_ref(&group).cast(), &mut batch, true);
        assert_eq!(batch.kept, [Global { sync: entries[1].sync, access: entries[1].access }]);
        let (list, log) = crate::host::pix_test_support::mock_host_list();
        sync_wait(&list);
        title_groups(&list, 1, std::ptr::from_ref(&group).cast());
        let next = [buffer([SYNC_COMPUTE_SHADING, 0x8], [ACCESS_SHADER_RESOURCE, 0x2])];
        title_groups(&list, 1, std::ptr::from_ref(&buffers(&next)).cast());
        log.assert_no_failures();
        assert_eq!(log.ops.lock().unwrap().len(), 3);
    }

    #[test]
    fn texture_layout_changes_and_discards_reach_the_list_but_empty_groups_do_not() {
        use crate::host::pix_test_support::{MockListPixOp::{Barrier, Global as MockGlobal}, mock_host_list};
        let (list, log) = mock_host_list();
        let mut change = tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0);
        change.sync = [SYNC_COMPUTE_SHADING, SYNC_COPY];
        change.access = [ACCESS_SHADER_RESOURCE, ACCESS_COPY_SOURCE];
        let discard = tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET, 1);
        // The mock counts groups without dereferencing their resource pointers.
        record(&list.list7, &[], &[]);
        record(&list.list7, &[], &[change]);
        record(&list.list7, &[FULL], &[discard]);
        log.assert_no_failures();
        assert_eq!(*log.ops.lock().unwrap(), [Barrier(1), MockGlobal(FULL), Barrier(1)]);
    }

    #[test]
    fn empty_barrier_batch_with_twin_pass_clears_full_adjacency() {
        assert!(after_full_state(true, &[], false, []));
        assert!(!after_full_state(false, &[], false, []));
        assert!(!after_full_state(true, &[], false, [false]));
        assert!(!after_full_state(true, &[], false, [true]));
        assert!(!after_full_state(true, &[], false, [false, true]));
    }

    #[test]
    fn full_barrier_with_trailing_twin_in_clears_adjacency_while_preceding_twin_out_keeps_it() {
        assert!(after_full_state(false, &[FULL], false, []));
        assert!(after_full_state(false, &[FULL], false, [false]));
        assert!(!after_full_state(false, &[FULL], false, [true]));
        assert!(!after_full_state(true, &[FULL], false, [false, true]));
        assert!(!after_full_state(true, &[FULL], true, []));
        let non_full = Global { sync: [SYNC_COPY, SYNC_COMPUTE_SHADING], access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE] };
        assert!(!after_full_state(true, &[non_full], false, [false]));
    }

    /// A texture in the common layout (where enhanced barriers meet the
    /// legacy common state) is taken to the unordered access layout for a
    /// compute shader's writes and back: the specification's layout for
    /// UNORDERED_ACCESS, with COMPUTE_SHADING ordering the writes, and the
    /// common layout held with all sync and the common access on the far
    /// side.
    #[test]
    fn around_unordered_access_goes_through_common() {
        let [to, back] = around_raw(std::ptr::null_mut(), WHOLE, LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS);
        assert_eq!(to.layout, [0, 3], "COMMON to UNORDERED_ACCESS");
        assert_eq!(to.sync, [0x1, 0x80], "ALL, then COMPUTE_SHADING");
        assert_eq!(to.access, [0, 0x10], "COMMON, then UNORDERED_ACCESS");
        assert_eq!(back.layout, [3, 0], "UNORDERED_ACCESS back to COMMON");
        assert_eq!(back.sync, [0x80, 0x1], "COMPUTE_SHADING, then ALL");
        assert_eq!(back.access, [0x10, 0], "UNORDERED_ACCESS, then COMMON");
        assert_eq!((to.sub, back.sub), (WHOLE, WHOLE));
        // Positive control: a copy's read still goes through COPY_SOURCE.
        let [copy, _] = around_raw(std::ptr::null_mut(), WHOLE, LAYOUT_COMMON, ACCESS_COPY_SOURCE);
        assert_eq!((copy.layout, copy.sync), ([0, 7], [0x1, 0x200]));
    }

    /// Every `D3D12_BARRIER_LAYOUT` value and how a compute shader reads a
    /// texture in it on a direct queue, by the specification's "Layout
    /// Access Compatibility": the layouts that hold SHADER_RESOURCE, those
    /// with the one access the title uses them for, and the rest refused.
    #[test]
    fn compute_reads_are_classified_for_every_layout() {
        use windows::Win32::Graphics::Direct3D12::*;
        let readable = [
            D3D12_BARRIER_LAYOUT_COMMON,
            D3D12_BARRIER_LAYOUT_PRESENT, // COMMON's other name
            D3D12_BARRIER_LAYOUT_GENERIC_READ,
            D3D12_BARRIER_LAYOUT_SHADER_RESOURCE,
            D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COMMON,
            D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_GENERIC_READ,
            D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_SHADER_RESOURCE,
        ];
        let moved = [
            (D3D12_BARRIER_LAYOUT_RENDER_TARGET, D3D12_BARRIER_ACCESS_RENDER_TARGET),
            (D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS),
            (D3D12_BARRIER_LAYOUT_COPY_SOURCE, D3D12_BARRIER_ACCESS_COPY_SOURCE),
            (D3D12_BARRIER_LAYOUT_COPY_DEST, D3D12_BARRIER_ACCESS_COPY_DEST),
            (D3D12_BARRIER_LAYOUT_RESOLVE_SOURCE, D3D12_BARRIER_ACCESS_RESOLVE_SOURCE),
            (D3D12_BARRIER_LAYOUT_RESOLVE_DEST, D3D12_BARRIER_ACCESS_RESOLVE_DEST),
            (D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_UNORDERED_ACCESS, D3D12_BARRIER_ACCESS_UNORDERED_ACCESS),
            (D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COPY_SOURCE, D3D12_BARRIER_ACCESS_COPY_SOURCE),
            (D3D12_BARRIER_LAYOUT_DIRECT_QUEUE_COPY_DEST, D3D12_BARRIER_ACCESS_COPY_DEST),
        ];
        let refused = [
            D3D12_BARRIER_LAYOUT_UNDEFINED,
            D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_WRITE,
            D3D12_BARRIER_LAYOUT_DEPTH_STENCIL_READ,
            D3D12_BARRIER_LAYOUT_SHADING_RATE_SOURCE,
            D3D12_BARRIER_LAYOUT_VIDEO_DECODE_READ,
            D3D12_BARRIER_LAYOUT_VIDEO_DECODE_WRITE,
            D3D12_BARRIER_LAYOUT_VIDEO_PROCESS_READ,
            D3D12_BARRIER_LAYOUT_VIDEO_PROCESS_WRITE,
            D3D12_BARRIER_LAYOUT_VIDEO_ENCODE_READ,
            D3D12_BARRIER_LAYOUT_VIDEO_ENCODE_WRITE,
            D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COMMON,
            D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_GENERIC_READ,
            D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_UNORDERED_ACCESS,
            D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_SHADER_RESOURCE,
            D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_SOURCE,
            D3D12_BARRIER_LAYOUT_COMPUTE_QUEUE_COPY_DEST,
            D3D12_BARRIER_LAYOUT_VIDEO_QUEUE_COMMON,
            D3D12_BARRIER_LAYOUT(LAYOUT_DISPLAYED as i32), // never a host layout ([`side`])
            D3D12_BARRIER_LAYOUT(32),
            D3D12_BARRIER_LAYOUT(i32::MAX),
        ];
        let null = std::ptr::null_mut();
        for layout in readable {
            let layout = layout.0 as u32;
            assert_eq!(classify_compute_read(layout), Some(ReadBracket::AlreadyReadable), "layout {layout}");
            let [there, back] = compute_read_raw(null, WHOLE, layout).expect("readable");
            assert_eq!((there.layout, back.layout), ([layout; 2], [layout; 2]), "the layout stays");
            assert_eq!((there.sync, back.sync), ([0x1, 0x80], [0x80, 0x1]), "ALL, COMPUTE_SHADING, ALL");
            assert_eq!((there.access, back.access), ([0, 0x80], [0x80, 0]), "COMMON, SHADER_RESOURCE, COMMON");
        }
        for (layout, access) in moved {
            let (before_layout, before_access) = (layout.0 as u32, access.0 as u32);
            assert_eq!(
                classify_compute_read(before_layout),
                Some(ReadBracket::Transition { before_layout, before_access }),
                "layout {before_layout}"
            );
            let [there, back] = compute_read_raw(null, [0; 6], before_layout).expect("readable once moved");
            assert_eq!((there.layout, back.layout), ([before_layout, 6], [6, before_layout]));
            assert_eq!((there.sync, back.sync), ([0x1, 0x80], [0x80, 0x1]));
            assert_eq!((there.access, back.access), ([before_access, 0x80], [0x80, before_access]));
            assert_eq!((there.sub, back.sub, there.flags, back.flags), ([0; 6], [0; 6], 0, 0), "no discard");
        }
        for layout in refused {
            assert_eq!(classify_compute_read(layout.0 as u32), None, "layout {}", layout.0);
            assert!(compute_read_raw(null, WHOLE, layout.0 as u32).is_none(), "layout {}", layout.0);
        }
        // Every value of the enumeration is in one list: -1 to 31.
        let mut all: Vec<i32> = readable.iter().chain(&refused).map(|l| l.0).chain(moved.iter().map(|m| m.0.0)).collect();
        all.sort_unstable();
        all.dedup();
        assert!((-1..32).all(|l| all.contains(&l)), "{all:?}");
    }

    /// The bracket on the card, the debug layer judging: a title texture is
    /// given a colour, taken to each layout a compute shader may find it in,
    /// and read there by a dispatch between the two barriers. Each reads the
    /// colour and the layer has nothing to say. The same read of a render
    /// target with no bracket is the control: the layer does object to it.
    #[test]
    #[ignore = "requires hardware D3D12 enhanced barriers and LARP_D3D12_DEBUG=1; run in isolation"]
    fn compute_reads_are_clean_in_every_layout_on_hardware() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
        const READ: &str = "Texture2D<float4> t : register(t0); RWByteAddressBuffer o : register(u0);
            [RootSignature(\"DescriptorTable(SRV(t0)), UAV(u0)\")]
            [numthreads(1, 1, 1)] void main() { o.Store4(0, asuint(t[uint2(3, 5)])); }";
        const COLOUR: [f32; 4] = [1.0, 0.0, 1.0, 0.0];
        let host = crate::host::host().expect("D3D12 host with enhanced barriers");
        let device = &host.device;
        let said = device.cast::<ID3D12InfoQueue>().expect("enable LARP_D3D12_DEBUG=1 with Windows Graphics Tools installed");
        // The layer's errors since the last call.
        let errors = || {
            let mut found = Vec::new();
            // SAFETY: the message queue's own calls; a message is read into
            // as many bytes as it says it takes, aligned for its header.
            unsafe {
                for i in 0..said.GetNumStoredMessages() {
                    let mut len = 0;
                    said.GetMessage(i, None, &mut len).unwrap();
                    let mut bytes = vec![0u64; len.div_ceil(8)];
                    let message = bytes.as_mut_ptr().cast::<D3D12_MESSAGE>();
                    said.GetMessage(i, Some(message), &mut len).unwrap();
                    if (*message).Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
                        let text = std::ffi::CStr::from_ptr((*message).pDescription.cast());
                        found.push(format!("{}: {}", (*message).ID.0, text.to_string_lossy()));
                    }
                }
                said.ClearStoredMessages();
            }
            found
        };
        // SAFETY (this block and the ones below): plain calls on live
        // objects of this test's own, which outlive the synchronous runs.
        let (queue, allocator, fence, views, target) = unsafe {
            let direct = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() };
            let heap = |kind, flags| D3D12_DESCRIPTOR_HEAP_DESC { Type: kind, NumDescriptors: 1, Flags: flags, NodeMask: 0 };
            (
                device.CreateCommandQueue::<ID3D12CommandQueue>(&direct).unwrap(),
                device.CreateCommandAllocator::<ID3D12CommandAllocator>(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap(),
                device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE).unwrap(),
                device
                    .CreateDescriptorHeap::<ID3D12DescriptorHeap>(&heap(
                        D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                        D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    ))
                    .unwrap(),
                device
                    .CreateDescriptorHeap::<ID3D12DescriptorHeap>(&heap(D3D12_DESCRIPTOR_HEAP_TYPE_RTV, D3D12_DESCRIPTOR_HEAP_FLAG_NONE))
                    .unwrap(),
            )
        };
        let buffer = |kind, flags, state| {
            let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 16,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                Flags: flags,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }.unwrap();
            made.unwrap()
        };
        let landed = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        let mut value = 0;
        // Runs a list of `texture` in `layout`, read with or without the
        // bracket: what the dispatch read, or the layer's errors.
        let mut run = |texture: &crate::resource::HostTexture, layout: u32, bracketed: bool| {
            let out = buffer(D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COMMON);
            let code = crate::host::compile(READ, windows::core::s!("main"), windows::core::s!("cs_5_1")).unwrap();
            let sub = if texture.shape() == [1, 1, 1] { WHOLE } else { [0; 6] };
            let entry = |from: u32, to: u32| {
                let of = |layout| match classify_compute_read(layout) {
                    Some(ReadBracket::Transition { before_access, .. }) => before_access,
                    _ => ACCESS_COMMON,
                };
                let resource = texture.texture.as_raw();
                Texture { sync: [SYNC_ALL; 2], access: [of(from), of(to)], layout: [from, to], resource, sub, flags: 0 }
            };
            unsafe {
                let root: ID3D12RootSignature = device.CreateRootSignature(0, &code).unwrap();
                let pipeline = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                };
                let pipeline: ID3D12PipelineState = device.CreateComputePipelineState(&pipeline).unwrap();
                allocator.Reset().unwrap();
                let list: ID3D12GraphicsCommandList =
                    device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, &pipeline).unwrap();
                let read = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
                };
                device.CreateShaderResourceView(&texture.texture, Some(&read), views.GetCPUDescriptorHandleForHeapStart());
                let rtv = target.GetCPUDescriptorHandleForHeapStart();
                device.CreateRenderTargetView(&texture.texture, None, rtv);
                record_textures(&list, &[entry(LAYOUT_COMMON, LAYOUT_RENDER_TARGET)]);
                list.ClearRenderTargetView(rtv, &COLOUR, None);
                record_textures(&list, &[entry(LAYOUT_RENDER_TARGET, layout)]);
                let around = bracketed.then(|| bracket_compute_read(texture, layout).expect("a layout to read in"));
                if let Some([there, _]) = &around {
                    record_textures(&list, std::slice::from_ref(there));
                }
                list.SetDescriptorHeaps(&[Some(views.clone())]);
                list.SetComputeRootSignature(&root);
                list.SetComputeRootDescriptorTable(0, views.GetGPUDescriptorHandleForHeapStart());
                list.SetComputeRootUnorderedAccessView(1, out.GetGPUVirtualAddress());
                list.Dispatch(1, 1, 1);
                if let Some([_, back]) = &around {
                    record_textures(&list, std::slice::from_ref(back));
                }
                record_textures(&list, &[entry(layout, LAYOUT_COMMON)]);
                let copied = Global { sync: [SYNC_COMPUTE_SHADING, SYNC_COPY], access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE] };
                record(&list.cast().unwrap(), &[copied], &[]);
                list.CopyBufferRegion(&landed, 0, &out, 0, 16);
                let closed = list.Close();
                if closed.is_ok() {
                    queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                    value += 1;
                    queue.Signal(&fence, value).unwrap();
                    fence.SetEventOnCompletion(value, Default::default()).unwrap(); // null event waits synchronously
                }
                let found = errors();
                if !found.is_empty() {
                    return Err(found);
                }
                closed.unwrap();
                let mut at = std::ptr::null_mut();
                landed.Map(0, None, Some(&mut at)).unwrap();
                let texel = at.cast::<[f32; 4]>().read();
                landed.Unmap(0, None);
                Ok(texel)
            }
        };
        let textures = [1u16, 3].map(|mips| {
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: 64,
                Height: 32,
                DepthOrArraySize: 1,
                MipLevels: mips,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            let mut title = std::ptr::null();
            let made = crate::resource::create_committed(
                std::ptr::null(),
                std::ptr::from_ref(&heap).cast(),
                0,
                std::ptr::from_ref(&desc).cast(),
                0,
                std::ptr::null(),
                &crate::resource::PAGEABLE_IIDS[0],
                &mut title,
            );
            assert_eq!(made, crate::object::S_OK);
            crate::resource::host_copy(title).expect("host texture")
        });
        errors();
        for texture in &textures {
            let mut read = 0;
            for layout in (0..32).filter(|&l| classify_compute_read(l).is_some()) {
                assert_eq!(run(texture, layout, true), Ok(COLOUR), "layout {layout}, {} mips", texture.shape()[0]);
                read += 1;
            }
            assert_eq!(read, 15, "the layouts read in");
            let found = run(texture, LAYOUT_RENDER_TARGET, false).expect_err("a render target read with no barrier");
            eprintln!("{} mips: clean in {read} layouts; with no bracket: {}", texture.shape()[0], found[0]);
        }
    }

    /// A barrier covers each named subresource once, whether it selects
    /// all, one by index, or a range of mips and slices of an array.
    #[test]
    fn each_subresource_of_a_range_is_cleared_once() {
        let pairs = |(m, s): (std::ops::Range<u32>, std::ops::Range<u32>)| {
            m.flat_map(move |mip| s.clone().map(move |slice| (mip, slice))).collect::<Vec<_>>()
        };
        let all = pairs(clear_ranges(4, 3, [ALL_SUBRESOURCES, 0, 0, 0, 0, 0]));
        assert_eq!(all.len(), 12);
        let mut unique = all.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), 12, "a subresource cleared twice: {all:?}");
        // Subresource 5 of 4 mips: mip 1 of slice 1.
        assert_eq!(pairs(clear_ranges(4, 3, [5, 0, 0, 0, 0, 0])), [(1, 1)]);
        // Mips 1-2 of slices 0-2, and a range cut to the texture's.
        assert_eq!(pairs(clear_ranges(4, 3, [1, 2, 0, 3, 0, 0])), [(1, 0), (1, 1), (1, 2), (2, 0), (2, 1), (2, 2)]);
        assert_eq!(pairs(clear_ranges(4, 3, [3, 5, 2, 9, 0, 0])), [(3, 2)]);
    }

    #[test]
    fn array_clear_views_cover_the_selected_slices_of_one_mip() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;
        for dimension in [D3D12_RESOURCE_DIMENSION_TEXTURE1D, D3D12_RESOURCE_DIMENSION_TEXTURE2D] {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: dimension,
                DepthOrArraySize: 8,
                MipLevels: 4,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                ..Default::default()
            };
            let kind = rtv_kind(dimension, true).expect("an array has an RTV kind");
            let (mips, slices) = clear_view_ranges(&desc, [1, 2, 3, 4, 0, 1]);
            assert_eq!(mips, 1..3);
            for mip in mips {
                let view = clear_view(&desc, kind, mip, &slices);
                assert_eq!(view.Format, DXGI_FORMAT_R8G8B8A8_UNORM);
                if dimension == D3D12_RESOURCE_DIMENSION_TEXTURE1D {
                    assert_eq!(view.ViewDimension, D3D12_RTV_DIMENSION_TEXTURE1DARRAY);
                    // SAFETY: clear_view initialized the 1D array member for this dimension.
                    let a = unsafe { view.Anonymous.Texture1DArray };
                    assert_eq!((a.MipSlice, a.FirstArraySlice, a.ArraySize), (mip, 3, 4));
                } else {
                    assert_eq!(view.ViewDimension, D3D12_RTV_DIMENSION_TEXTURE2DARRAY);
                    // SAFETY: clear_view initialized the 2D array member for this dimension.
                    let a = unsafe { view.Anonymous.Texture2DArray };
                    assert_eq!((a.MipSlice, a.FirstArraySlice, a.ArraySize, a.PlaneSlice), (mip, 3, 4, 0));
                }
            }
        }
    }

    #[test]
    fn cleared_slots_reserves_one_view_per_nonempty_mip_of_the_largest_clear() {
        use windows::Win32::Graphics::Direct3D12::*;
        for (dimension, depth, slices) in [
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 8, 8),
            (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 8, 8),
            (D3D12_RESOURCE_DIMENSION_TEXTURE3D, 8, 1),
            (D3D12_RESOURCE_DIMENSION_TEXTURE2D, 1, 1),
            (D3D12_RESOURCE_DIMENSION_TEXTURE1D, 1, 1),
        ] {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: dimension,
                DepthOrArraySize: depth,
                MipLevels: 4,
                ..Default::default()
            };
            let ranges = |sub| clear_view_ranges(&desc, sub);
            let all = ranges([ALL_SUBRESOURCES, 0, 0, 0, 0, 0]);
            assert_eq!(all, (0..4, 0..slices));
            let part = ranges([1, 2, 0, u32::MAX, 0, 1]);
            assert_eq!(cleared_slots([part.clone()]), 2);
            assert_eq!(cleared_slots([all, part]), 4);
            assert_eq!(cleared_slots([ranges([1, 2, slices, 1, 0, 1])]), 0);
            assert_eq!(cleared_slots([ranges([4, 1, 0, 1, 0, 1])]), 0);
        }
    }

    /// A range's counts may name all that remain: neither runs past its
    /// type nor names nothing.
    #[test]
    fn a_range_of_all_that_remains_is_cut_to_the_texture() {
        assert_eq!(clear_ranges(4, 3, [1, u32::MAX, 2, u32::MAX, 0, 1]), (1..4, 2..3));
    }

    #[test]
    fn a_three_dimensional_clear_visits_each_mip_once() {
        // A 3D resource has one array slice; clear_range uses WSize=u32::MAX
        // for its Texture3D view so that each mip clears the full volume.
        assert_eq!(
            clear_ranges(4, 1, [ALL_SUBRESOURCES, 0, 0, 0, 0, 0]),
            (0..4, 0..1)
        );
    }

    /// Which entries give a pooled texture zeros, and how: those that
    /// discard it into a layout its shaders read it in, or read and write
    /// it in. The others are told apart for the count.
    #[test]
    fn a_pooled_texture_discarded_for_shaders_is_given_zeros() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL as DEPTH, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET as TARGET,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS as UNORDERED, D3D12_RESOURCE_FLAG_NONE as NONE,
        };
        const R11G11B10: u32 = 26;
        const RGBA8_TYPELESS: u32 = 27;
        let u = LAYOUT_UNDEFINED;
        for to in [
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_DIRECT_UNORDERED_ACCESS,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_COPY_SOURCE,
            LAYOUT_DIRECT_GENERIC_READ,
        ] {
            let taken = |flags, made, format, samples| taken([u, to], flags, made, format, samples);
            assert_eq!(taken(1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Cleared), "layout {to}");
            assert_eq!(taken(1, UNORDERED, R11G11B10, 1), Some(Taken::Copied), "layout {to}");
            assert_eq!(taken(1, UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Copied), "layout {to}");
            assert_eq!(taken(1, TARGET | UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Other), "layout {to}");
            assert_eq!(taken(0, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Kept), "layout {to}");
            assert_eq!(taken(1, TARGET, R11G11B10, 4), Some(Taken::Samples), "layout {to}");
            assert_eq!(taken(1, DEPTH, 40, 1), Some(Taken::Other), "layout {to}");
            assert_eq!(taken(1, NONE, R11G11B10, 1), Some(Taken::Other), "layout {to}");
        }
        for to in [LAYOUT_RENDER_TARGET, LAYOUT_DEPTH_STENCIL_WRITE, LAYOUT_COPY_DEST, LAYOUT_RESOLVE_DEST] {
            assert_eq!(taken([u, to], 1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Written), "layout {to}");
        }
        // Not taken into use: it was before, or is let go.
        assert_eq!(taken([LAYOUT_RENDER_TARGET, LAYOUT_UNORDERED_ACCESS], 1, TARGET, R11G11B10, 1), None);
        assert_eq!(taken([LAYOUT_SHADER_RESOURCE, u], 1, TARGET, R11G11B10, 1), None);
        // The host's own constants for the clear's barriers (D3D12's).
        assert_eq!((SYNC_RENDER_TARGET, ACCESS_RENDER_TARGET), (0x40, 0x8));
    }

    /// A texture left as it is is named once for each shape and use, and no
    /// more than [`LEFT_NAMED`] are.
    #[test]
    fn a_texture_left_as_it_is_is_named_once_and_so_are_only_so_many() {
        let left = Left {
            size: [1664, 936, 1],
            mips: 1,
            samples: 1,
            format: 28,
            made: 1,
            taken: Taken::Written,
            layout: LAYOUT_RENDER_TARGET,
            sync: SYNC_RENDER_TARGET,
        };
        let mut named = Vec::new();
        assert!(left_new(&mut named, left));
        assert!(!left_new(&mut named, left), "named already");
        for other in [
            Left { size: [1664, 936, 2], ..left },
            Left { format: 29, ..left },
            Left { taken: Taken::Kept, ..left },
            Left { layout: LAYOUT_COPY_DEST, ..left },
        ] {
            assert!(left_new(&mut named, other), "{other:?}");
        }
        for width in 1.. {
            if !left_new(&mut named, Left { size: [width, 1, 1], ..left }) {
                break;
            }
        }
        assert_eq!(named.len(), LEFT_NAMED);
    }

    /// Which pooled textures are made with the render target flag added:
    /// those with unordered access and nothing else the flag would change
    /// the clear route for ([`clearable_with`]).
    #[test]
    fn a_pooled_texture_with_unordered_access_alone_is_made_clearable() {
        const TARGET: u32 = 1;
        const DEPTH: u32 = 2;
        const UNORDERED: u32 = 4;
        const DENY_SHADER_RESOURCE: u32 = 8;
        const R11G11B10: u32 = 26;
        const RGBA8_TYPELESS: u32 = 27;
        let any = |_: u32| true;
        assert!(clearable_with(UNORDERED, R11G11B10, 1, any));
        assert!(clearable_with(UNORDERED | DENY_SHADER_RESOURCE, R11G11B10, 1, any));
        // Already a target, or a depth texture: nothing to add.
        assert!(!clearable_with(TARGET | UNORDERED, R11G11B10, 1, any));
        assert!(!clearable_with(DEPTH | UNORDERED, 40, 1, any));
        // No unordered access: it is not copied into either.
        assert!(!clearable_with(0, R11G11B10, 1, any));
        assert!(!clearable_with(TARGET, R11G11B10, 1, any));
        // Several samples, a typeless format, and a format the host does not render to.
        assert!(!clearable_with(UNORDERED, R11G11B10, 4, any));
        assert!(!clearable_with(UNORDERED, RGBA8_TYPELESS, 1, any));
        assert!(!clearable_with(UNORDERED, R11G11B10, 1, |_| false));
        // The host is asked about the texture's own format.
        assert!(clearable_with(UNORDERED, R11G11B10, 1, |format| format == R11G11B10));
        assert!(!clearable_with(UNORDERED, 28, 1, |format| format == R11G11B10));
    }

    /// With the flag a texture the rule takes is given zeros by a clear; a
    /// texture the rule leaves stays on the route it had.
    #[test]
    fn the_flag_the_rule_adds_moves_a_texture_from_the_copy_to_the_clear() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET as TARGET, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS as UNORDERED,
        };
        const R11G11B10: u32 = 26;
        const RGBA8_TYPELESS: u32 = 27;
        let layout = [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS];
        assert!(clearable_with(4, R11G11B10, 1, |_| true));
        assert_eq!(taken(layout, 1, UNORDERED, R11G11B10, 1), Some(Taken::Copied));
        assert_eq!(taken(layout, 1, TARGET | UNORDERED, R11G11B10, 1), Some(Taken::Cleared));
        assert!(!clearable_with(4, RGBA8_TYPELESS, 1, |_| true));
        assert_eq!(taken(layout, 1, UNORDERED, RGBA8_TYPELESS, 1), Some(Taken::Copied));
    }

    #[test]
    fn structure_copy_waits_name_the_copy_stage() {
        use windows::Win32::Graphics::Direct3D12::{
            D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
            D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE,
            D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE,
            D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE,
        };
        assert_eq!(SYNC_BUILD_RTAS, D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32);
        assert_eq!(SYNC_COPY_RTAS, D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE.0 as u32);
        assert_eq!(ACCESS_RTAS_READ, D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ.0 as u32);
        assert_eq!(ACCESS_RTAS_WRITE, D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE.0 as u32);

        // Legacy Wine-only path: Wait::StructureCopyBefore / Wait::StructureCopyAfter.
        let legacy_before = Wait::StructureCopyBefore.global();
        assert_eq!(legacy_before.sync[0] & (SYNC_BUILD_RTAS | SYNC_COPY_RTAS), SYNC_BUILD_RTAS | SYNC_COPY_RTAS);
        assert_eq!(legacy_before.sync[1], SYNC_COPY_RTAS);
        assert_eq!(legacy_before.access, [ACCESS_RTAS_WRITE, ACCESS_RTAS_READ]);

        let legacy_after = Wait::StructureCopyAfter.global();
        assert_eq!(legacy_after.sync[0] & SYNC_COPY_RTAS, SYNC_COPY_RTAS);
        assert_eq!(legacy_after.sync[1], SYNC_ALL);
        assert_eq!(legacy_after.access, [ACCESS_RTAS_WRITE, ACCESS_COMMON]);

        // Opt-in deferred path: vkd3d-proton also needs the copy stage explicitly on both sides.
        let (list, log) = mock_deferred_host_list!();
        begin_rt(&list, false, [(1, 2)].into_iter());
        flush(&list);
        let ops = log.ops.lock().unwrap();
        let [crate::host::pix_test_support::MockListPixOp::Global(before),
             crate::host::pix_test_support::MockListPixOp::Global(after)] = ops.as_slice() else {
            panic!("expected both RT copy barriers, got {ops:?}");
        };
        assert_ne!(before.sync[0] & SYNC_COPY, 0);
        assert_ne!(before.access[0] & ACCESS_COPY_DEST, 0);
        assert_ne!(before.sync[1] & SYNC_COPY_RTAS, 0);
        assert_ne!(before.access[1] & ACCESS_RTAS_READ, 0);
        assert_ne!(before.access[1] & ACCESS_RTAS_WRITE, 0);
        assert_ne!(after.sync[0] & SYNC_COPY_RTAS, 0);
        assert_ne!(after.access[0] & ACCESS_RTAS_WRITE, 0);
    }

    #[test]
    fn compute_runs_are_cut_only_where_asked_and_on_nvidia_under_wine() {
        assert_eq!(compute_run_limit(None, true), 0, "off unless asked");
        assert_eq!(compute_run_limit(Some(" 64 "), true), 64);
        assert_eq!(compute_run_limit(Some("many"), true), 0);
        assert_eq!(compute_run_limit(Some("64"), false), 0);
        let run = std::sync::atomic::AtomicU32::new(0);
        let due: Vec<bool> = (0..7).map(|_| run_is_full(&run, 3, 1)).collect();
        assert_eq!(due, [false, false, false, true, false, false, true]);
        // Calls of several dispatches: ahead of the one that would pass the limit, and never
        // ahead of a list's first.
        let run = std::sync::atomic::AtomicU32::new(0);
        let due: Vec<bool> = [2, 1, 1, 5, 1].map(|n| run_is_full(&run, 3, n)).to_vec();
        assert_eq!(due, [false, false, true, true, true]);
        assert!(!run_is_full(&std::sync::atomic::AtomicU32::new(0), 3, 5));
    }

    /// Every title dispatch is counted right ahead of its recording, and a list opened again
    /// starts at 0. (Read in the source: recording one takes a device.)
    #[test]
    fn title_dispatches_are_counted_ahead_of_their_recording() {
        let draw = include_str!("draw.rs").replace('\r', "");
        let direct = draw.split_once("pub(crate) fn dispatch(&mut self").unwrap().1;
        let direct = &direct[..direct.find("order_compute_output(self, list, p);").unwrap()];
        assert!(direct.find("barriers::compute_run(list, 1)").unwrap() < direct.find(".Dispatch(").unwrap());
        let ahead = &draw[..draw.find("crate::indirect::execute_split(list, signature, (&bounded, at)").unwrap()];
        let close = &ahead[ahead.len() - 600..];
        assert!(close.contains("if kind == DISPATCH && parts.is_none() {\n            crate::barriers::compute_run(list, max);"));
        // One in parts: each part is a call of its own and is counted in the loop.
        let indirect = include_str!("indirect.rs").replace('\r', "");
        let parts = indirect.split_once("for part in split_records(at, plan) {").unwrap().1;
        let parts = &parts[..parts.find("\n        }\n").unwrap()];
        assert!(parts.find("barriers::compute_run(list, 1)").unwrap() < parts.find("ExecuteIndirect(").unwrap());
        assert!(include_str!("host.rs").contains("self.compute_run.store(0, Ordering::Relaxed);"));
    }

    /// The wait is ahead of the one program, on an Intel adapter, unless asked otherwise.
    #[test]
    fn exposure_wait_is_for_one_program_on_intel_adapters() {
        // Unset: by the adapter's vendor.
        assert!(exposure_waits(None, true, EXPOSURE_SUMS));
        assert!(exposure_waits(None, true, "214CAE4F6E1EF745"));
        assert!(!exposure_waits(None, false, EXPOSURE_SUMS));
        // Asked: whatever the adapter.
        assert!(exposure_waits(Some(true), false, EXPOSURE_SUMS));
        assert!(!exposure_waits(Some(false), true, EXPOSURE_SUMS));
        // No other program, however asked: the one before it, the tonemap, none.
        for hash in [EXPOSURE_CLEARS, "6318f669e4f17d65", "", "214cae4f6e1ef74", "214cae4f6e1ef7450"] {
            for asked in [None, Some(true), Some(false)] {
                for intel in [false, true] {
                    assert!(!exposure_waits(asked, intel, hash), "{hash:?} {asked:?} intel={intel}");
                }
            }
        }
    }

    /// The wait is one D3D12 takes as a global barrier, names the compute stage and
    /// unordered access alone, and orders no indirect arguments (it widens nothing).
    #[test]
    fn exposure_wait_is_a_compute_unordered_access_barrier() {
        assert_eq!(EXPOSURE_WAIT.sync, [SYNC_COMPUTE_SHADING; 2]);
        assert_eq!(EXPOSURE_WAIT.access, [ACCESS_UNORDERED_ACCESS; 2]);
        assert!(EXPOSURE_WAIT.global_takes());
        assert!(EXPOSURE_WAIT.known());
        assert!(!EXPOSURE_WAIT.orders_indirect());
        assert_ne!(EXPOSURE_WAIT, FULL);
    }

    #[test]
    fn sync_none_is_kept_only_with_no_access() {
        let cases = [
            (LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, false),
            (LAYOUT_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS, true),
            (LAYOUT_COPY_DEST, ACCESS_COPY_DEST, false),
            (LAYOUT_RENDER_TARGET, ACCESS_COMMON, false),
        ];
        for (layout, access, depth_unordered) in cases {
            let (_, actual_access, sync) = side(layout, access, SYNC_NONE, depth_unordered);
            assert_ne!(actual_access, ACCESS_NO_ACCESS);
            assert_eq!(sync, SYNC_ALL);
        }

        assert_eq!(
            side(LAYOUT_SHADER_RESOURCE, ACCESS_NO_ACCESS, SYNC_NONE, false),
            (LAYOUT_GENERIC_READ, ACCESS_NO_ACCESS, SYNC_NONE),
        );
        assert_eq!(
            side(LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE, false),
            (LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE),
        );
    }

    #[test]
    fn the_exposure_flush_is_for_the_two_programs_on_intel_under_windows() {
        assert_eq!(EXPOSURE_FLUSH.sync, [SYNC_ALL, SYNC_COMPUTE_SHADING]);
        assert_eq!(EXPOSURE_FLUSH.access, [ACCESS_COMMON, ACCESS_COMMON]);
        assert!(EXPOSURE_FLUSH.global_takes());
        assert!(EXPOSURE_FLUSH.known());
        for hash in [EXPOSURE_SUMS, EXPOSURE_METERS, "E622B718B6D9B057"] {
            assert!(exposure_flushes(None, true, hash), "{hash}");
            assert!(!exposure_flushes(None, false, hash), "{hash}: no other host");
            assert!(exposure_flushes(Some(true), false, hash), "{hash}: asked for");
            assert!(!exposure_flushes(Some(false), true, hash), "{hash}: asked off");
        }
        for asked in [None, Some(true)] {
            assert!(!exposure_flushes(asked, true, EXPOSURE_CLEARS));
            assert!(!exposure_flushes(asked, true, "0000000000000000"));
        }
    }

    #[test]
    fn sync_all_is_never_combined_with_other_scopes() {
        let (_, _, sync) = side(
            LAYOUT_SHADER_RESOURCE,
            ACCESS_SHADER_RESOURCE,
            SYNC_ALL | SYNC_COPY,
            false,
        );
        assert_eq!(sync, SYNC_ALL);
    }

    /// A list's own entries give a layout only where one covers the
    /// subresource, the last of them; with none there is nothing to fall
    /// back on, which [`resolve_subresource_layout`] takes `initial` for.
    #[test]
    fn a_list_states_a_layout_only_for_what_its_entries_cover() {
        let shape = [4, 3, 1];
        let mip_one = ([1, 1, 0, 3, 0, 1], LAYOUT_COPY_DEST);
        let of = |entries: &[([u32; 6], u32)], at| stated_subresource_layout(shape, entries.iter().copied(), at);
        assert_eq!(of(&[], 0), None);
        assert_eq!(of(&[mip_one], 0), None, "another mip's entry");
        assert_eq!(of(&[mip_one], 5), Some(LAYOUT_COPY_DEST), "mip 1 of slice 1");
        assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, [mip_one], 0), Some(LAYOUT_COMMON));
        let whole = [(WHOLE, LAYOUT_RENDER_TARGET), (WHOLE, LAYOUT_GENERIC_READ), mip_one];
        assert_eq!(of(&whole, 0), Some(LAYOUT_GENERIC_READ), "the last that covers it");
        assert_eq!(of(&whole, 12), None, "no such subresource");
    }

    #[test]
    fn the_global_pair_around_a_copys_read_is_taken_by_the_host() {
        for g in AROUND_COPY_READS {
            assert!(g.global_takes() && g.known(), "{g:?}");
        }
        assert_eq!(AROUND_COPY_READS[0].access[0], ACCESS_UNORDERED_ACCESS | ACCESS_COPY_DEST, "not any access");
    }

    /// The pair around a compute read is one D3D12 takes as global
    /// barriers, and orders the compute stage against everything on both
    /// sides. Naming the read behind any access would be refused.
    #[test]
    fn the_global_pair_around_a_compute_read_is_taken_by_the_host() {
        let [before, after] = global_compute_read();
        assert_eq!((before.sync, after.sync), ([0x1, 0x80], [0x80, 0x1]), "ALL, COMPUTE_SHADING, ALL");
        assert_eq!((before.access, after.access), ([0, 0], [0x80, 0]), "any, then SHADER_RESOURCE to any");
        for g in [before, after] {
            assert!(g.global_takes() && g.known(), "{g:?}");
        }
        assert!(!Global { access: [ACCESS_COMMON, ACCESS_SHADER_RESOURCE], ..before }.global_takes());
    }

    #[test]
    fn global_takes_rejects_non_common_layout_transitions_to_common() {
        const ACCESS_RENDER_TARGET: u32 = 0x8;
        const ACCESS_DEPTH_STENCIL_READ: u32 = 0x40;
        const ACCESS_RESOLVE_DEST: u32 = 0x1000;
        let g = |access| Global { sync: [SYNC_ALL, SYNC_ALL], access };

        assert!(!g([ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_DEPTH_STENCIL_READ, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_RENDER_TARGET, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_RESOLVE_DEST, ACCESS_COMMON]).global_takes());
        assert!(!g([ACCESS_COMMON, ACCESS_COPY_SOURCE]).global_takes());

        assert!(g([ACCESS_COMMON, ACCESS_COMMON]).global_takes());
        assert!(g([ACCESS_UNORDERED_ACCESS, ACCESS_COMMON]).global_takes());
        assert!(g([ACCESS_COPY_SOURCE | ACCESS_COPY_DEST, ACCESS_COMMON]).global_takes());
        assert!(g([0x2, ACCESS_COMMON]).global_takes());
    }

    #[test]
    fn normalize_globals_checks_the_widened_access_pair() {
        let mut read = Read::default();
        for access in [ACCESS_SHADER_RESOURCE, ACCESS_DEPTH_STENCIL_WRITE] {
            read.kept.push(Global {
                sync: [SYNC_ALL, SYNC_EXECUTE_INDIRECT],
                access: [access, ACCESS_INDIRECT_ARGUMENT],
            });
        }
        read.normalize_globals();
        assert!(read.kept.iter().all(|g| g.sync == [SYNC_ALL, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING]));
        assert_eq!(read.kept[0].access, [ACCESS_SHADER_RESOURCE, ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE]);
        assert_eq!(read.kept[1].access, [ACCESS_COMMON; 2]);
        #[cfg(feature = "diagnostics")]
        assert_eq!((read.widened, read.any_access), (2, 1));
    }

    #[test]
    fn host_access_rewrites_depth_stencil_write_to_common_global_barrier() {
        let mut r = Read::default();
        r.take(Global {
            sync: [SYNC_DEPTH_STENCIL, SYNC_ALL],
            access: [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
        });
        r.normalize_globals();
        assert_eq!(r.kept.len(), 1);
        assert_eq!(r.kept[0].sync, [SYNC_DEPTH_STENCIL, SYNC_ALL]);
        assert_eq!(r.kept[0].access, [ACCESS_COMMON, ACCESS_COMMON]);
        #[cfg(feature = "diagnostics")]
        assert_eq!(r.any_access, 1);
    }

    #[test]
    fn copy_source_holds_only_compatible_layouts() {
        for layout in [LAYOUT_COMMON, LAYOUT_GENERIC_READ, LAYOUT_COPY_SOURCE, LAYOUT_DIRECT_GENERIC_READ] {
            assert!(holds(layout, ACCESS_COPY_SOURCE), "layout {layout} should allow COPY_SOURCE");
        }
        for layout in [
            LAYOUT_RENDER_TARGET,
            LAYOUT_UNORDERED_ACCESS,
            LAYOUT_COPY_DEST,
            LAYOUT_SHADER_RESOURCE,
            LAYOUT_UNDEFINED,
        ] {
            assert!(!holds(layout, ACCESS_COPY_SOURCE), "layout {layout} must be bracketed before COPY_SOURCE");
        }
    }

    #[test]
    fn multi_subresource_nonzero_mip_and_slice_layouts_require_copy_source_bracket() {
        // 4 mips x 3 array slices x 1 plane (12 subresources total)
        let shape = [4, 3, 1];
        let mip2_slice0 = 2; // mip 2, slice 0
        let mip1_slice2 = 1 + 2 * 4; // mip 1, slice 2 => flattened index 9

        let entries = [
            // Whole texture starts in shader resource
            (WHOLE, LAYOUT_SHADER_RESOURCE),
            // Transition mip 2, slice 0 (single-subresource index) to render target
            ([mip2_slice0, 0, 0, 0, 0, 0], LAYOUT_RENDER_TARGET),
            // Transition mips 1..3 of slices 1..3 (range) to UAV
            ([1, 2, 1, 2, 0, 1], LAYOUT_UNORDERED_ACCESS),
            // Unrelated transition on slice 0 mip 0 must not overwrite mip 2 or slice 2
            ([0, 0, 0, 0, 0, 0], LAYOUT_COPY_SOURCE),
        ];

        let rt_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, mip2_slice0).unwrap();
        assert_eq!(rt_layout, LAYOUT_RENDER_TARGET);
        assert!(!holds(rt_layout, ACCESS_COPY_SOURCE));

        let uav_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, mip1_slice2).unwrap();
        assert_eq!(uav_layout, LAYOUT_UNORDERED_ACCESS);
        assert!(!holds(uav_layout, ACCESS_COPY_SOURCE));

        // Mip 0, slice 0 was moved to COPY_SOURCE and needs no layout bracket
        let copy_layout = resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 0).unwrap();
        assert_eq!(copy_layout, LAYOUT_COPY_SOURCE);
        assert!(holds(copy_layout, ACCESS_COPY_SOURCE));

        // Out-of-bounds subresource returns None
        assert_eq!(resolve_subresource_layout(shape, LAYOUT_COMMON, entries, 12), None);
    }

    #[test]
    fn defined_terminal_after_side_still_cuts_the_next_list() {
        let cases = [
            (LAYOUT_DEPTH_STENCIL_WRITE, false, LAYOUT_DEPTH_STENCIL_WRITE),
            (LAYOUT_DEPTH_STENCIL_READ, false, LAYOUT_DEPTH_STENCIL_READ),
            (LAYOUT_COMMON, false, LAYOUT_COMMON),
            (LAYOUT_SHADER_RESOURCE, false, LAYOUT_GENERIC_READ),
            (LAYOUT_UNORDERED_ACCESS, true, LAYOUT_COMMON),
            (LAYOUT_RENDER_TARGET, false, LAYOUT_RENDER_TARGET),
        ];
        for (layout, depth_unordered, expected_layout) in cases {
            let (native, terminal) = after_side(layout, ACCESS_NO_ACCESS, SYNC_NONE, depth_unordered);
            assert_eq!(native, (expected_layout, ACCESS_COMMON, SYNC_ALL));
            let mut scope = std::collections::HashMap::new();
            assert!(!scope_cut(&mut scope, [(1, false, terminal)]));
            assert!(!scope_cut(&mut scope, [(2, false, false)]));
            assert!(scope_cut(&mut scope, [(1, false, false)]), "in-list work must not erase the title's scope end");
        }
    }

    #[test]
    fn undefined_discard_and_nonterminal_after_sides_stay_intact() {
        assert_eq!(
            after_side(LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE, false),
            ((LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE), true),
        );
        assert_eq!(
            after_side(LAYOUT_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE, SYNC_DEPTH_STENCIL, false),
            ((LAYOUT_DEPTH_STENCIL_WRITE, ACCESS_DEPTH_STENCIL_WRITE, SYNC_DEPTH_STENCIL), false),
        );
        // A malformed NONE with a real access was already normalized by `side`.
        assert_eq!(
            after_side(LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS, SYNC_NONE, false),
            ((LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS, SYNC_ALL), false),
        );
    }

    #[test]
    fn scope_ends_between_a_discard_and_the_next_use_of_the_texture() {
        use std::collections::HashMap;
        let mut scope = HashMap::new();
        // A list that takes texture 1 out of UNDEFINED and leaves it
        // UNDEFINED again (before and after SyncNONE) opens the scope.
        assert!(!scope_cut(&mut scope, [(1, true, true)]));
        // Another texture shares the scope.
        assert!(!scope_cut(&mut scope, [(2, false, false)]));
        // Texture 1 again: left with SyncAfter NONE, so a new scope.
        assert!(scope_cut(&mut scope, [(1, true, true)]));
        // The new scope holds only that list's textures.
        assert_eq!(scope.len(), 1);
        assert!(!scope_cut(&mut scope, [(3, true, false)]));
    }

    #[test]
    fn scope_ends_before_sync_before_none_on_a_named_texture() {
        use std::collections::HashMap;
        let mut scope = HashMap::new();
        assert!(!scope_cut(&mut scope, [(1, false, false)]));
        // A barrier from UNDEFINED (SyncBefore NONE) on a texture the scope
        // already named.
        assert!(scope_cut(&mut scope, [(1, true, false)]));
        // Plain uses of a named texture never end the scope.
        assert!(!scope_cut(&mut scope, [(1, false, false)]));
        assert!(!scope_cut(&mut scope, [(1, false, false), (2, false, false)]));
        // But a use after a SyncAfter NONE does.
        assert!(!scope_cut(&mut scope, [(2, false, true)]));
        assert!(scope_cut(&mut scope, [(2, false, false)]));
    }

    /// The rule of [`scope_cut`] in two passes: the whole list against the
    /// previous lists, then its own accesses added.
    fn scope_cut_in_two_passes(scope: &mut std::collections::HashMap<usize, bool>, named: &[(usize, bool, bool)]) -> bool {
        let cut = named.iter().any(|(t, before_none, _)| scope.get(t).is_some_and(|after_none| *after_none || *before_none));
        if cut {
            scope.clear();
        }
        for &(t, _, after_none) in named {
            *scope.entry(t).or_insert(false) |= after_none;
        }
        cut
    }

    #[test]
    fn scope_cut_matches_the_two_pass_rule_over_random_lists() {
        // xorshift64: the same lists on every run.
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 16) % below
        };
        let (mut cuts, mut kept) = (0, 0);
        for _ in 0..200 {
            let mut one = std::collections::HashMap::new();
            let mut two = std::collections::HashMap::new();
            for _ in 0..40 {
                // Up to 12 of 48 textures, each once, in a random order.
                let mut textures: Vec<usize> = (0..48).collect();
                let named: Vec<(usize, bool, bool)> = (0..next(13))
                    .map(|_| {
                        let t = textures.swap_remove(next(textures.len() as u64) as usize);
                        (t, next(12) == 0, next(12) == 0)
                    })
                    .collect();
                let cut = scope_cut(&mut one, named.iter().copied());
                assert_eq!(cut, scope_cut_in_two_passes(&mut two, &named), "{named:?}");
                assert_eq!(one, two, "{named:?}");
                if cut { cuts += 1 } else { kept += 1 }
            }
        }
        assert!(cuts > 100 && kept > 100, "both outcomes must be tried: {cuts} cuts, {kept} without");
    }

    #[test]
    fn a_cut_found_at_the_last_texture_keeps_only_this_lists_accesses() {
        let mut scope = std::collections::HashMap::new();
        assert!(!scope_cut(&mut scope, [(1, false, false), (2, false, true)]));
        // 1 and 3 are added before 2 shows the cut; 1's entry of the old
        // scope must not leak its state, nor 2's its SyncAfter NONE.
        assert!(scope_cut(&mut scope, [(1, false, true), (3, false, false), (2, false, false)]));
        assert_eq!(scope, std::collections::HashMap::from([(1, true), (3, false), (2, false)]));
    }

    fn tex(resource: usize, sub: u32, from: u32, to: u32, flags: u32) -> Texture {
        Texture {
            sync: [from, to],
            access: [from, to],
            layout: [from, to],
            resource: resource as *mut core::ffi::c_void,
            sub: [sub, 0, 0, 0, 0, 0],
            flags,
        }
    }

    /// [`tex`] with a whole subresource range of its own.
    fn ranged(resource: usize, sub: [u32; 6], from: u32, to: u32, flags: u32) -> Texture {
        Texture {
            sync: [from, to],
            access: [from, to],
            layout: [from, to],
            resource: resource as *mut core::ffi::c_void,
            sub,
            flags,
        }
    }

    /// Runs [`zeroed_batch`] on a fresh scratch and hands out copies of its
    /// three outputs, so the assertions read typed values.
    fn batch(textures: &[Texture], zeroed: &[usize]) -> (Vec<Texture>, Vec<Texture>, Vec<usize>) {
        let mut scratch = BatchScratch::new();
        zeroed_batch(textures, zeroed, &mut scratch);
        (scratch.first.clone(), scratch.then.clone(), scratch.cleared.clone())
    }

    /// A resource named again after its discard-into-read entry: cleared
    /// once in RENDER_TARGET, the intermediate entries dropped (they would
    /// transition it out of RENDER_TARGET, from a layout it is not in),
    /// and restored straight to the layout its last entry names.
    /// Unrelated entries pass through untouched; a different subresource
    /// range of the same resource never collapses.
    #[test]
    fn a_resource_named_twice_is_cleared_once_and_restored_to_its_final_layout() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, 4, 0),
            tex(0x1000, 0, LAYOUT_COPY_SOURCE, LAYOUT_GENERIC_READ, 0),
            tex(0x1000, 1, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0], "one clear, at the picked entry");
        assert_eq!(first.len(), 3, "both later same-range entries dropped, the rest kept");
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[0].access[1], ACCESS_RENDER_TARGET);
        assert_eq!(first[0].sync[1], SYNC_RENDER_TARGET);
        assert_eq!(first[1].resource as usize, 0x2000, "the unrelated entry passes through");
        assert_eq!(first[1].layout, textures[2].layout);
        assert_eq!(first[2].sub, textures[4].sub, "another subresource range is not collapsed");
        assert_eq!(first[2].layout, textures[4].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ], "restored to the final layout");
        assert_eq!(then[0].sync[1], textures[3].sync[1]);
        assert_eq!(then[0].access[1], textures[3].access[1]);
    }

    /// The common case is unchanged: a picked entry named nowhere else is
    /// retargeted, cleared, and restored to its own layout.
    #[test]
    fn a_resource_named_once_keeps_its_whole_batch() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0]);
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].layout, textures[1].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE]);
    }

    /// The overlap predicate: the whole meets every range; two singles meet
    /// only at the same index; a single meets a range without the mip count;
    /// two ranges meet where their mip and slice spans cross.
    #[test]
    fn ranges_overlap_is_whole_and_index_and_span() {
        let whole = WHOLE;
        let s0 = [0, 0, 0, 0, 0, 0];
        let s1 = [1, 0, 0, 0, 0, 0];
        let r12 = [1, 2, 0, 2, 0, 1];
        assert!(ranges_overlap(whole, s1));
        assert!(ranges_overlap(s1, whole));
        assert!(!ranges_overlap(s0, s1), "two different singles are different subresources");
        assert!(ranges_overlap([0, 0, 0, 1, 0, 1], s0), "singles of one index meet whatever the rest of their arrays carry");
        assert!(!ranges_overlap(s0, [1, 0, 0, 1, 0, 1]), "singles of distinct indices do not meet");
        assert!(ranges_overlap(s1, s1));
        assert!(ranges_overlap(s1, r12), "a single cannot be placed against a range without the mip count");
        assert!(ranges_overlap(r12, [2, 2, 1, 2, 0, 1]), "mips 1-2 slices 0-1 meet mips 2-3 slices 1-2");
        assert!(!ranges_overlap(r12, [3, 1, 2, 1, 0, 1]), "mips 1-2 slices 0-1 meet neither mip 3 slice 2");
        assert!(ranges_overlap(r12, r12));
    }

    /// A whole range picked, named again later by a single subresource: the
    /// ranges overlap without being equal, so the batch stays as the title
    /// stated it — no clear, no rewrite, no restore ([`zeroed_batch`]).
    #[test]
    fn an_overlapping_later_range_leaves_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty(), "the overlap leaves no clear");
        assert!(then.is_empty(), "the overlap leaves no restore");
        assert_eq!(first.len(), 3);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// Two ranges of one resource that cross — mips 1-2 of slices 0-1 and
    /// mips 2-3 of slices 1-2 meet at mip 2, slice 1 — leave the batch as
    /// the title stated it; ranges that do not cross still collapse into
    /// the picked entry.
    #[test]
    fn crossing_ranges_leave_the_batch_and_disjoint_ones_collapse() {
        let crossing = [2, 2, 1, 2, 0, 1];
        let apart = [3, 1, 2, 1, 0, 1];
        let picked = [1, 2, 0, 2, 0, 1];
        let textures = [
            ranged(0x1000, picked, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, crossing, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty(), "the crossing leaves no clear");
        assert!(then.is_empty(), "the crossing leaves no restore");
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, textures[0].layout);
        assert_eq!(first[1].layout, textures[1].layout);
        let textures = [
            ranged(0x1000, picked, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, apart, LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
            ranged(0x1000, picked, LAYOUT_COPY_SOURCE, LAYOUT_GENERIC_READ, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, vec![0], "the disjoint range does not leave the batch");
        assert_eq!(first.len(), 2, "the equal later entry dropped, the disjoint one kept");
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].sub, apart, "the disjoint range passes through");
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ]);
    }

    /// A single subresource against a later range of mips and slices: the
    /// index cannot be placed against the range without the texture's mip
    /// count, so it is taken to meet it and the batch stays as stated.
    #[test]
    fn a_single_subresource_against_a_later_range_is_taken_to_meet_it() {
        let textures = [
            tex(0x1000, 5, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [1, 2, 0, 2, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty());
        assert!(then.is_empty());
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, textures[0].layout);
        assert_eq!(first[1].layout, textures[1].layout);
    }

    /// The single form names one index and ignores the rest of its array
    /// ([`subresource_in_range`]), so two singles of one resource with
    /// different arrays but the same index meet: the pick is not injected,
    /// the batch stands as the title stated it — no clear, no restore, and
    /// the later entry's shader-read-to-copy-source stands against the
    /// layout the resource is actually in ([`zeroed_batch`]).
    #[test]
    fn two_singles_of_one_index_leave_the_batch_as_the_title_stated() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [0, 0, 0, 1, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert!(cleared.is_empty(), "the same-index single leaves no clear");
        assert!(then.is_empty(), "the same-index single leaves no restore");
        assert_eq!(first.len(), 2);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// The boundary: singles of distinct indices are different
    /// subresources, so the pick still collapses — index 0 cleared in
    /// RENDER_TARGET and restored to its own layout, index 1's entry
    /// passing through as stated ([`zeroed_batch`]).
    #[test]
    fn singles_of_distinct_indices_still_collapse() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            ranged(0x1000, [1, 0, 0, 1, 0, 1], LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_SOURCE, 0),
        ];
        let (first, then, cleared) = batch(&textures, &[0]);
        assert_eq!(cleared, [0], "distinct indices do not meet: the pick stands");
        assert_eq!(first.len(), 2);
        assert_eq!(first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        assert_eq!(first[1].layout, textures[1].layout);
        assert_eq!(then.len(), 1);
        assert_eq!(then[0].layout, [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE]);
    }

    /// Both overlapping entries picked: a whole range and a single
    /// subresource of one resource, both discarded into a read layout.
    /// The first sees the later overlap and the second sees the earlier
    /// one, so neither is injected — no clear, no restore, and every
    /// barrier stands as the title stated it ([`zeroed_batch`]).
    #[test]
    fn both_overlapping_entries_in_the_set_leave_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[0, 1]);
        assert!(cleared.is_empty(), "the overlap leaves no clear");
        assert!(then.is_empty(), "the overlap leaves no restore");
        assert_eq!(first.len(), 2);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// A picked entry whose overlapping range comes first and is no
    /// candidate itself: the symmetric check still sees it, so the batch
    /// stays as the title stated it.
    #[test]
    fn an_overlapping_earlier_range_leaves_the_batch_as_the_title_stated() {
        let textures = [
            ranged(0x1000, WHOLE, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[1]);
        assert!(cleared.is_empty(), "the earlier overlap leaves no clear");
        assert!(then.is_empty(), "the earlier overlap leaves no restore");
        assert_eq!(first.len(), 2);
        for (kept, stated) in first.iter().zip(&textures) {
            assert_eq!(kept.layout, stated.layout, "the batch is as the title stated it");
            assert_eq!(kept.access, stated.access);
            assert_eq!(kept.sync, stated.sync);
            assert_eq!(kept.resource, stated.resource);
            assert_eq!(kept.sub, stated.sub);
        }
    }

    /// When the clears' view slots cannot be reserved, the injection drops:
    /// the title's own batch stands with nothing cleared and nothing
    /// restored, never a transition through RENDER_TARGET as though the
    /// clear had happened ([`zero_plan`]). Nothing to reserve: the
    /// injection stands without a reservation.
    #[test]
    fn a_failed_view_reserve_leaves_the_batch_as_the_title_stated() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0),
        ];
        let mut scratch = BatchScratch::new();
        assert!(
            zero_plan(&textures, &[0], 16, |_| Err(()), &mut scratch).is_none(),
            "the reserve failure drops the injection"
        );
        assert!(zero_plan(&textures, &[0], 16, |_| Ok(()), &mut scratch).is_some());
        assert_eq!(scratch.cleared, vec![0]);
        assert_eq!(scratch.then.len(), 1);
        assert_eq!(scratch.first[0].layout, [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET]);
        let calls = std::cell::Cell::new(0);
        zero_plan(&textures, &[0], 0, |_| {
            calls.set(calls.get() + 1);
            Ok(())
        }, &mut scratch)
        .unwrap();
        assert_eq!(calls.get(), 0, "nothing to reserve: no reservation is made");
    }

    /// A failed plan after a planned one carries no stale state: the failure
    /// empties the scratch's clears and restores, so the caller's "nothing
    /// cleared, nothing restored" does not pick up the last call's
    /// ([`zero_plan`]). Without that emptying the next call would clear the
    /// last call's picks a second time and record its restores.
    #[test]
    fn a_failed_plan_after_a_planned_one_carries_no_stale_state() {
        let planned = [tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1)];
        let failed = [tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_COPY_SOURCE, 0)];
        let mut scratch = BatchScratch::new();
        assert!(zero_plan(&planned, &[0], 0, |_| Ok(()), &mut scratch).is_some());
        assert_eq!(scratch.cleared, vec![0], "the planned call clears its pick");
        assert!(zero_plan(&failed, &[0], 16, |_| Err(()), &mut scratch).is_none());
        assert!(scratch.cleared.is_empty(), "the failure leaves no clear behind");
        assert!(scratch.then.is_empty(), "the failure leaves no restore behind");
        assert!(scratch.first.is_empty(), "the failure leaves no rewritten entries behind");
    }

    /// A call that takes a texture into use and lets it go again may take
    /// another of the same memory into use behind it: the first is given no
    /// zeros, which would land in the second.
    #[test]
    fn a_texture_the_call_lets_go_again_is_given_no_zeros() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 1),
            tex(0x1000, 0, LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
        ];
        let (first, then, cleared) = batch(&textures, &[0, 2]);
        assert_eq!(cleared, [2]);
        assert_eq!(first.iter().map(|t| t.layout).collect::<Vec<_>>(), [
            [LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE],
            [LAYOUT_SHADER_RESOURCE, LAYOUT_UNDEFINED],
            [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET],
        ]);
        assert_eq!(then.iter().map(|t| t.resource as usize).collect::<Vec<_>>(), [0x2000]);
        let (mut there, mut back) = (Vec::new(), Vec::new());
        copied_batch(&textures, &[0, 2], &mut there, &mut back);
        assert_eq!(there.iter().map(|t| t.resource as usize).collect::<Vec<_>>(), [0x2000]);
        assert_eq!(back.len(), 1);
    }

    /// The copies' barriers leave from and return to where the title's
    /// chain of the texture ends, once for a texture named twice, and wait
    /// for all work ahead; a range that overlaps another gets none.
    #[test]
    fn zeros_are_copied_in_behind_the_titles_batch() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
            tex(0x1000, 0, LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ, 0),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
            ranged(0x2000, WHOLE, LAYOUT_UNORDERED_ACCESS, LAYOUT_GENERIC_READ, 0),
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_GENERIC_READ, 1),
        ];
        let (mut there, mut back) = (Vec::new(), Vec::new());
        copied_batch(&textures, &[0, 2, 4], &mut there, &mut back);
        assert_eq!((there.len(), back.len()), (1, 1));
        let (there, back) = (there[0], back[0]);
        assert_eq!((there.resource as usize, back.resource as usize), (0x1000, 0x1000));
        assert_eq!((there.layout, back.layout), ([LAYOUT_GENERIC_READ, LAYOUT_COPY_DEST], [LAYOUT_COPY_DEST, LAYOUT_GENERIC_READ]));
        assert_eq!((there.sync, back.sync), ([SYNC_ALL, SYNC_COPY], [SYNC_COPY, textures[4].sync[1]]));
        assert_eq!((there.access[1], back.access), (ACCESS_COPY_DEST, [ACCESS_COPY_DEST, textures[4].access[1]]));
        assert_eq!((there.flags, back.flags), (0, 0), "the zeros are not discarded");
    }

    /// The copied barriers use the per-thread buffers already warmed by the
    /// zeroed batch: the before-copy vector is cleared, while restore barriers
    /// append after the zeroed entries already in the second batch.
    #[test]
    fn copied_batches_reuse_scratch_after_warmup() {
        let textures = [
            tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
            tex(0x2000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1),
        ];
        let restore = tex(0x3000, 0, LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE, 0);
        let mut scratch = BatchScratch::new();

        scratch.split(textures.len(), 1);
        scratch.then.push(restore);
        scratch.first.push(restore);
        copied_batch(&textures, &[0, 1], &mut scratch.first, &mut scratch.then);
        assert_eq!(scratch.first.len(), 2);
        assert_ne!(scratch.first[0].resource as usize, 0x3000);
        assert_eq!(scratch.then.len(), 3);
        assert_eq!(scratch.then[0].resource as usize, 0x3000);
        let first_ptr = scratch.first.as_ptr();
        let then_ptr = scratch.then.as_ptr();
        let first_capacity = scratch.first.capacity();
        let then_capacity = scratch.then.capacity();

        scratch.split(textures.len(), 1);
        scratch.then.push(restore);
        scratch.first.push(restore);
        copied_batch(&textures, &[0, 1], &mut scratch.first, &mut scratch.then);
        assert_eq!(scratch.then.len(), 3);
        assert_eq!(scratch.then[0].resource as usize, 0x3000);
        assert_eq!(scratch.first.as_ptr(), first_ptr);
        assert_eq!(scratch.then.as_ptr(), then_ptr);
        assert_eq!(scratch.first.capacity(), first_capacity);
        assert_eq!(scratch.then.capacity(), then_capacity);
    }
    /// A buffer of shared memory that begins waits for all there was, and one
    /// that was written hands it on as it ends. Reads end without a wait, and
    /// an entry with a stage on both sides is not touched.
    #[test]
    fn a_buffer_that_begins_or_ends_in_shared_memory_leaves_a_wait() {
        const UAV: u32 = ACCESS_UNORDERED_ACCESS;
        const READ: u32 = ACCESS_SHADER_RESOURCE;
        const CS: u32 = SYNC_COMPUTE_SHADING;
        const NO: u32 = ACCESS_NO_ACCESS;
        let any = [ACCESS_COMMON; 2];
        for (sync, access, wait) in [
            ([SYNC_NONE, CS], [NO, UAV], Some(([SYNC_ALL, CS], any))),
            ([SYNC_NONE, CS], [NO, READ], Some(([SYNC_ALL, CS], any))),
            ([SYNC_NONE, SYNC_SPLIT], [NO, UAV], Some(([SYNC_ALL, SYNC_ALL], any))),
            ([CS, SYNC_NONE], [UAV, NO], Some(([CS, SYNC_ALL], [UAV, ACCESS_COMMON]))),
            ([SYNC_COPY, SYNC_NONE], [ACCESS_COPY_DEST, NO], Some(([SYNC_COPY, SYNC_ALL], [ACCESS_COPY_DEST, ACCESS_COMMON]))),
            ([SYNC_ALL, SYNC_NONE], [ACCESS_COMMON, NO], Some(([SYNC_ALL, SYNC_ALL], any))),
            ([SYNC_SPLIT, SYNC_NONE], [READ, NO], Some(([SYNC_ALL, SYNC_ALL], any))),
            ([CS, SYNC_NONE], [READ, NO], None),
            ([SYNC_NONE, SYNC_NONE], [NO, NO], None),
            ([CS, SYNC_COPY], [UAV, ACCESS_COPY_SOURCE], None),
        ] {
            let expected = wait.map(|(sync, access)| Global { sync, access });
            assert_eq!(memory_wait(Global { sync, access }), expected, "{sync:x?} {access:x?}");
        }
    }

    fn call(list: &crate::host::HostList, kind: u32, count: usize, records: *const u8) {
        let group = Group { kind, count: count as u32, records };
        title_groups(list, 1, std::ptr::from_ref(&group).cast());
    }

    /// The title's call through to the host's list: the wait of a buffer in
    /// shared memory is recorded, that of any other is dropped as before.
    #[test]
    fn the_waits_of_a_buffer_in_shared_memory_reach_the_host() {
        use crate::host::pix_test_support::MockListPixOp;
        use windows::core::Interface;
        let [shared, own] = [(); 2].map(|()| crate::resource::copyback_tests::title_buffer());
        SHARES_MEMORY.set(Some(shared.as_raw() as usize));
        const CS: u32 = SYNC_COMPUTE_SHADING;
        let record = |of: &ID3D12Resource, sync, access| BufferRecord {
            sync,
            access,
            resource: of.as_raw() as usize,
            offset: 0,
            size: u64::MAX,
        };
        let end = ([CS, SYNC_NONE], [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS]);
        let begin = ([SYNC_NONE, CS], [ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS]);
        for (of, (sync, access), expected) in [
            (&shared, end, Some(Global { sync: [CS, SYNC_ALL], access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON] })),
            (&shared, begin, Some(Global { sync: [SYNC_ALL, CS], access: [ACCESS_COMMON; 2] })),
            (&own, end, None),
            (&own, begin, None),
        ] {
            let (list, log) = crate::host::pix_test_support::mock_host_list();
            call(&list, GROUP_BUFFER, 1, std::ptr::from_ref(&record(of, sync, access)).cast());
            let recorded = log.ops.lock().unwrap().clone();
            assert_eq!(recorded, expected.map(MockListPixOp::Global).into_iter().collect::<Vec<_>>(), "{sync:x?}");
            log.assert_no_failures();
        }
        SHARES_MEMORY.set(None);
    }

    /// A pooled texture taken into use with no wait waits for all there was,
    /// whatever it is taken into use for; the list still has the title's own
    /// NONE, by which it starts a new submission. Nothing else is widened.
    #[test]
    fn a_pooled_texture_that_begins_waits_for_what_had_its_memory() {
        use crate::resource::copyback_tests::{host_texture, pooled_host_texture, title_texture_hosted_by};
        use windows::core::Interface;
        const RT: u32 = SYNC_RENDER_TARGET;
        let entry = |layout: [u32; 2], sync: [u32; 2], access: [u32; 2]| (layout, sync, access);
        let begins = |sync| {
            entry([LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET], [sync, RT], [ACCESS_NO_ACCESS, ACCESS_RENDER_TARGET])
        };
        let ends = entry([LAYOUT_RENDER_TARGET, LAYOUT_UNDEFINED], [RT, SYNC_NONE], [ACCESS_RENDER_TARGET, ACCESS_NO_ACCESS]);
        for (pooled, (layout, sync, access), waits, none) in [
            (true, begins(SYNC_NONE), SYNC_ALL, true),
            (true, begins(SYNC_COMPUTE_SHADING), SYNC_COMPUTE_SHADING, false),
            (false, begins(SYNC_NONE), SYNC_NONE, true),
            (true, ends, RT, false),
        ] {
            let copy = if pooled { pooled_host_texture() } else { host_texture() };
            let title = title_texture_hosted_by(std::sync::Arc::clone(&copy));
            let (mut list, log) = crate::host::pix_test_support::mock_host_list();
            // (No look at the host's own description of the texture.)
            list.is_direct = false;
            let record = TextureRecord { sync, access, layout, resource: title.as_raw() as usize, sub: WHOLE, flags: 0, _pad: 0 };
            call(&list, GROUP_TEXTURE, 1, std::ptr::from_ref(&record).cast());
            let recorded = log.texture_syncs.lock().unwrap().clone();
            assert_eq!(recorded, [[waits, sync[1]]], "pooled {pooled}, {sync:x?}");
            let stated = crate::host::pix_test_support::stated_nones(&list);
            assert_eq!(stated.iter().map(|n| n[0]).collect::<Vec<_>>(), [none], "pooled {pooled}, {sync:x?}");
            log.assert_no_failures();
        }
    }

    /// Zeros wait for the memory's last use where the title's entry waits
    /// for nothing; a wait the title states stays as it is.
    #[test]
    fn zeros_wait_for_what_used_the_memory_before() {
        let mut entry = tex(0x1000, 0, LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS, 1);
        for (stated, waits) in [(SYNC_NONE, SYNC_ALL), (SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING)] {
            entry.sync = [stated, SYNC_COMPUTE_SHADING];
            entry.access[0] = ACCESS_NO_ACCESS;
            wait_for_the_memory(&mut entry);
            assert_eq!((entry.sync, entry.access[0]), ([waits, SYNC_COMPUTE_SHADING], ACCESS_NO_ACCESS));
        }
    }

    #[test]
    fn zero_texels_retries_a_failed_allocation_next_frame() {
        let zeros = std::sync::OnceLock::new();
        let failed = std::sync::atomic::AtomicU64::new(0);
        assert_eq!(zero_texels_with(&zeros, &failed, || 0, || None), None);
        let retry = || panic!("retried in the same frame");
        assert_eq!(zero_texels_with(&zeros, &failed, || 0, retry), None);
        assert_eq!(zero_texels_with(&zeros, &failed, || 1, || Some(7)), Some(&7));
    }

    #[test]
    fn zero_texels_reuses_the_buffer_without_reading_the_frame() {
        let zeros = std::sync::OnceLock::new();
        let failed = std::sync::atomic::AtomicU64::new(0);
        let first = zero_texels_with(&zeros, &failed, || 5, || Some(7)).unwrap();
        let frame = || panic!("read the frame");
        let next = zero_texels_with(&zeros, &failed, frame, || panic!("allocated again")).unwrap();
        assert!(std::ptr::eq(first, next));
    }

    #[test]
    fn zero_texels_keeps_newer_failed_frame_across_overlapping_and_spanning_failures() {
        const TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
        let zeros = std::sync::OnceLock::new();
        let failed = std::sync::atomic::AtomicU64::new(0);
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();

        let (zeros_ref, failed_ref) = (&zeros, &failed);
        std::thread::scope(|s| {
            let worker = s.spawn(move || {
                let res = zero_texels_with(zeros_ref, failed_ref, || 10, || {
                    entered_tx.send(()).expect("signal frame 10 entry");
                    release_rx.recv_timeout(TIMEOUT).expect("wait for frame 11 failure");
                    None
                });
                assert_eq!(res, None);
            });
            entered_rx.recv_timeout(TIMEOUT).expect("frame 10 worker entered make");
            assert_eq!(zero_texels_with(&zeros, &failed, || 11, || None), None);
            release_tx.send(()).expect("release frame 10 worker");
            worker.join().expect("frame 10 worker completed");
        });

        assert_eq!(zero_texels_with(&zeros, &failed, || 11, || panic!("retried in frame 11")), None);
        assert_eq!(zero_texels_with(&zeros, &failed, || 12, || Some(7)), Some(&7));

        let zeros_span = std::sync::OnceLock::new();
        let failed_span = std::sync::atomic::AtomicU64::new(0);
        let frame = std::sync::atomic::AtomicU64::new(20);
        let clock = || frame.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(
            zero_texels_with(&zeros_span, &failed_span, clock, || {
                frame.store(21, std::sync::atomic::Ordering::Relaxed);
                None
            }),
            None
        );
        assert_eq!(
            zero_texels_with(&zeros_span, &failed_span, clock, || panic!("retried in finish frame 21")),
            None
        );
        frame.store(22, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(zero_texels_with(&zeros_span, &failed_span, clock, || Some(9)), Some(&9));
    }

    /// The boxes of a subresource cover each row of each slice once, none
    /// taking more than the buffer of zeros holds.
    #[test]
    fn boxes_of_zeros_cover_a_subresource_once() {
        // 3840x2160 and 160x90x128 of 8 bytes a texel, one row past a
        // buffer, slices larger than it, and a single texel.
        for (height, depth, pitch) in [(2160, 1, 30720), (90, 128, 1280), (1025, 1, 8192), (1100, 3, 8192), (1, 1, 256)] {
            let mut seen = vec![0u8; (height * depth) as usize];
            for [y, z, rows, slices] in zero_boxes(height, depth, pitch) {
                assert!(u64::from(rows) * u64::from(slices) * u64::from(pitch) <= ZERO_TEXELS);
                for z in z..z + slices {
                    for y in y..y + rows {
                        seen[(z * height + y) as usize] += 1;
                    }
                }
            }
            assert!(seen.iter().all(|&n| n == 1), "{height} rows, {depth} slices of {pitch} bytes a row");
        }
        assert_eq!(zero_boxes(2160, 1, 30720).count(), 8);
        assert_eq!(zero_boxes(90, 128, 1280).count(), 2);
    }

    /// Every texture dimension the allocator places a render target in has
    /// a view kind, so no pooled target's clear is silently skipped; a
    /// buffer is no render target.
    #[test]
    fn every_texture_dimension_has_a_render_target_view_kind() {
        use windows::Win32::Graphics::Direct3D12::*;
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE1D, false), Some(RtvKind::Texture1D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE1D, true), Some(RtvKind::Texture1DArray));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE2D, false), Some(RtvKind::Texture2D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE2D, true), Some(RtvKind::Texture2DArray));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_TEXTURE3D, true), Some(RtvKind::Texture3D));
        assert_eq!(rtv_kind(D3D12_RESOURCE_DIMENSION_BUFFER, false), None);
    }

    #[test]
    fn texture_copy_indices_release_oversized_storage() {
        let mut read = Read::default();
        let entries = crate::host::KEEP_BYTES / std::mem::size_of::<(usize, usize)>() + 1;
        read.copy_indices.reserve(entries);
        read.copy_indices.insert(1, 0);
        read.clear_copies();
        assert_eq!(read.copy_indices.capacity(), 0);
    }

    #[test]
    fn texture_copy_indices_keep_first_occurrence_across_promotion_and_clear() {
        use crate::resource::copyback_tests::host_texture;
        use std::sync::Arc;

        let copies: Vec<_> = (0..TEXTURE_COPY_LINEAR_LIMIT + 1).map(|_| host_texture()).collect();
        let mut read = Read::default();
        let (small, extra) = copies.split_at(TEXTURE_COPY_LINEAR_LIMIT);
        for (at, copy) in small.iter().enumerate() {
            assert_eq!(read.copy_index(copy), at);
        }
        assert!(read.copy_indices.is_empty());
        let same_texture = small[3].clone();
        assert_eq!(read.copy_index(&same_texture), 3);
        assert_eq!(read.copy_index(&extra[0]), small.len());
        for (at, copy) in copies.iter().enumerate().rev() {
            assert_eq!(read.copy_index(copy), at);
            assert!(Arc::ptr_eq(&read.copies[at], copy));
        }
        assert_eq!(read.copies.len(), copies.len());
        assert_eq!(read.copy_indices.len(), copies.len());
        let capacity = read.copy_indices.capacity();

        read.clear_copies();
        assert!(read.copy_indices.is_empty());
        assert!(read.copies.is_empty());
        assert_eq!(read.copy_indices.capacity(), capacity);
        assert_eq!(read.copy_index(&extra[0]), 0);
        assert_eq!(read.copy_index(&small[3]), 1);
        assert!(read.copy_indices.is_empty());
        read.clear_copies();

        for (at, copy) in copies.iter().rev().enumerate() {
            assert_eq!(read.copy_index(copy), at);
        }
        assert_eq!(read.copy_index(&extra[0]), 0);
        assert_eq!(read.copy_index(&small[0]), copies.len() - 1);
        assert_eq!(read.copy_indices.capacity(), capacity);
    }

    /// cargo test -p larp-gpu --lib --release texture_copy_index_cost -- --ignored --nocapture
    #[test]
    #[ignore = "CPU microbenchmark"]
    fn texture_copy_index_cost() {
        use crate::resource::copyback_tests::host_texture;
        use std::{hint::black_box, time::Instant};

        const REPEATS: usize = 2000;
        let copies: Vec<_> = (0..MOST_RECORDS).map(|_| host_texture()).collect();
        let mut read = Read::default();
        for n in [8, 64, 128, 256, copies.len(), 8] {
            let copies = &copies[..n];
            for repeats in [false, true] {
                let run = |read: &mut Read| {
                    for copy in black_box(copies) {
                        black_box(read.copy_index(copy));
                    }
                    if repeats {
                        for copy in black_box(copies).iter().rev() {
                            black_box(read.copy_index(copy));
                        }
                    }
                    read.clear_copies();
                };
                for _ in 0..100 {
                    run(&mut read);
                }
                let mut samples = [0; 7];
                for sample in &mut samples {
                    let start = Instant::now();
                    for _ in 0..REPEATS {
                        run(&mut read);
                    }
                    *sample = start.elapsed().as_nanos();
                }
                samples.sort_unstable();
                let per_call = samples[3] as f64 / REPEATS as f64;
                eprintln!("{n} distinct textures, repeat={repeats}, median {per_call:.1} ns per call");
            }
        }
    }

    #[test]
    fn barrier_compiler_preserves_explicit_copy_and_default_widening() {
        let read = |widen| side_with_copy(LAYOUT_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING, false, widen);
        assert_eq!(
            read(true),
            (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE, SYNC_COMPUTE_SHADING | SYNC_COPY),
        );
        assert_eq!(read(false), (LAYOUT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING));
        assert_eq!(
            side_with_copy(LAYOUT_DIRECT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING, false, false),
            (LAYOUT_DIRECT_GENERIC_READ, ACCESS_SHADER_RESOURCE, SYNC_COMPUTE_SHADING),
        );
        assert_eq!(
            side_with_copy(LAYOUT_GENERIC_READ, ACCESS_COPY_SOURCE, SYNC_COPY, false, false),
            (LAYOUT_GENERIC_READ, ACCESS_COPY_SOURCE, SYNC_COPY),
        );
    }

    #[test]
    fn barrier_compiler_window_visibility_narrows_eligible_uav_buffers_and_falls_back() {
        use crate::host::pix_test_support::{
            MockListPixOp, mock_host_list, mock_resource, mock_uav_buffer_resource,
        };

        let (mut list, log) = mock_host_list();
        list.pending_barriers.compiler = true;
        let uav = mock_uav_buffer_resource();
        let uav_raw = uav.as_raw() as usize;
        let ineligible = mock_resource();

        // Eligible UAV buffers narrow to deduplicated buffer barriers.
        record_buffer_wait(&list, Wait::WindowVisibility, &[&uav, &uav]);
        // Empty set or any ineligible buffer falls back to the global wait.
        record_buffer_wait(&list, Wait::WindowVisibility, &[]);
        record_buffer_wait(&list, Wait::WindowVisibility, &[&uav, &ineligible]);
        log.assert_no_failures();

        let expected = Wait::WindowVisibility.global();
        assert_eq!(
            log.ops.lock().unwrap().as_slice(),
            &[
                MockListPixOp::BufferBarrier(uav_raw, expected),
                MockListPixOp::Global(expected),
                MockListPixOp::Global(expected),
            ]
        );
    }

    #[test]
    fn window_visibility_orders_its_writes_for_later_consumers() {
        let order = Wait::after_compute("a1f6cdf8874960a9").unwrap().global();
        assert!(order.global_takes() && order.orders_indirect());
        assert_eq!(order.sync, [SYNC_COMPUTE_SHADING, SYNC_ALL]);
        assert_eq!(order.access, [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON]);
        assert!(Wait::after_compute("577248728544d74b").is_none());
    }

    fn transition_for_batch_test(resource: usize) -> Transition {
        Transition {
            resource,
            subresource: u32::MAX,
            before: 0,
            after: 0x80,
        }
    }

    #[test]
    fn transition_runs_split_before_repeated_resources() {
        let all = [
            transition_for_batch_test(1),
            transition_for_batch_test(2),
            transition_for_batch_test(1),
            transition_for_batch_test(3),
            transition_for_batch_test(2),
        ];
        let mut seen = crate::host::FastSet::default();
        let runs: Vec<&[Transition]> = transition_runs(&all, &mut seen).collect();
        assert_eq!(runs, vec![&all[..2], &all[2..]]);
    }

    #[test]
    fn transition_runs_split_only_at_record_limit() {
        let all: Vec<Transition> = (0..MOST_RECORDS as usize + 5)
            .map(transition_for_batch_test)
            .collect();
        let mut seen = crate::host::FastSet::default();
        let runs: Vec<usize> = transition_runs(&all, &mut seen).map(<[Transition]>::len).collect();
        assert_eq!(runs, vec![MOST_RECORDS as usize, 5]);
    }

    #[test]
    fn transition_runs_are_empty_without_transitions() {
        let mut seen = crate::host::FastSet::default();
        assert_eq!(transition_runs(&[], &mut seen).count(), 0);
    }

    #[test]
    fn compute_copy_scopes_are_valid_buffer_barriers_and_default_off() {
        assert!(!Pending::default().compute_copy);
        assert!(!Pending::with_deferred(true).compute_copy);
        let [before_src, before_dst] = compute_scopes();
        assert_eq!(before_src, Global { sync: [SYNC_ALL, SYNC_COMPUTE_SHADING], access: [ACCESS_COMMON, ACCESS_SHADER_RESOURCE] });
        assert_eq!(before_dst, Global { sync: [SYNC_ALL, SYNC_COMPUTE_SHADING], access: [ACCESS_COMMON, ACCESS_UNORDERED_ACCESS] });
        for g in [before_src, before_dst] {
            assert!(buffer_access(g));
            let mut after = g;
            after.sync.reverse();
            after.access.reverse();
            assert!(buffer_access(after));
        }
    }

    #[test]
    fn fed_heap_title_barriers_narrow_with_aliases_only_when_enabled() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
        if crate::host::host().is_none() {
            return;
        }
        let mut bytes = vec![0u8; 256 * 1024];
        let start = bytes.as_ptr() as u64;
        let len = bytes.len() as u64;
        let object = title_buffer_at(&mut bytes);
        let resource = object.as_raw() as usize;
        crate::shadow::unregister(resource, start);
        let feed = crate::shadow::Shadow::register_barrier_feed(resource, start, len, true);
        assert!(feed.fed() && feed.has_grids());
        // Single-target UAV helpers must keep rejecting grid-aliased backings.
        assert_eq!(shadow_backing(&feed, start, len), Err(Fallback::Heapfeed));

        let entry = BufferRecord { resource, ..buffer([SYNC_COPY; 2], [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE]) };
        let merge_entry = BufferRecord {
            resource,
            ..buffer([SYNC_COPY, SYNC_COMPUTE_SHADING], [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE])
        };
        let no_access = BufferRecord { resource, ..buffer([SYNC_COPY; 2], [ACCESS_NO_ACCESS, ACCESS_COPY_DEST]) };

        let mut expected_resources = vec![feed.buffer.as_raw() as usize];
        for step in 0..3 {
            if step == 1 {
                let (a1, _, _) = feed.on_element(start + 4, 12).expect("alias 1");
                expected_resources.push(a1.as_raw() as usize);
            } else if step == 2 {
                let (a2, _, _) = feed.on_element(start + 8, 12).expect("alias 2");
                expected_resources.push(a2.as_raw() as usize);
            }

            // Default OFF preserves Fallback::Heapfeed.
            assert_eq!(exclusive_buffer_with(entry, false).err(), Some(Fallback::Heapfeed));
            let (list, log) = mock_host_list();
            let mut targets = crate::host::FastMap::default();
            let mut bufs = Vec::new();
            assert_eq!(narrow_entry_with(&list, entry, &mut targets, &mut bufs, true, false), Err(Fallback::Heapfeed));
            assert!(bufs.is_empty());

            // Opt-in ON emits per-buffer barriers for primary + all initialized aliases.
            assert!(exclusive_buffer_with(entry, true).is_ok());
            assert_eq!(narrow_entry_with(&list, entry, &mut targets, &mut bufs, true, true), Ok(()));
            assert_eq!(bufs.len(), expected_resources.len());
            let got: Vec<usize> = bufs.iter().map(|b| b.pResource.as_ref().unwrap().as_raw() as usize).collect();
            assert_eq!(got, expected_resources);

            // Second record on the same fed heap coalesces without duplicating barriers.
            assert_eq!(narrow_entry_with(&list, merge_entry, &mut targets, &mut bufs, true, true), Ok(()));
            assert_eq!(bufs.len(), expected_resources.len());
            for barrier in &bufs {
                assert_eq!(barrier.SyncAfter.0 as u32, SYNC_COPY | SYNC_COMPUTE_SHADING);
                assert_eq!(barrier.AccessAfter.0 as u32, ACCESS_COPY_SOURCE | ACCESS_SHADER_RESOURCE);
            }

            // NO_ACCESS remains a Scope fallback even when fed narrowing is enabled.
            assert_eq!(exclusive_buffer_with(no_access, true).err(), Some(Fallback::Scope));

            // Live title_groups matches the process's LARP_NARROW_FED_BARRIERS switch.
            let group = buffers(std::slice::from_ref(&entry));
            title_groups(&list, 1, std::ptr::from_ref(&group).cast());
            log.assert_no_failures();
            let ops = log.ops.lock().unwrap();
            let scope = Global { sync: [SYNC_COPY; 2], access: [ACCESS_COPY_DEST, ACCESS_COPY_SOURCE] };
            if narrow_buffers() && narrow_fed_barriers() {
                let expected: Vec<MockListPixOp> = expected_resources
                    .iter()
                    .map(|&raw| MockListPixOp::BufferBarrier(raw, scope))
                    .collect();
                assert_eq!(*ops, expected);
            } else {
                assert_eq!(*ops, [MockListPixOp::Global(scope)]);
            }
        }
        crate::shadow::unregister(resource, start);
    }

    #[test]
    fn fed_heap_copy_buffers_narrow_with_aliases_only_when_enabled() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
        if crate::host::host().is_none() {
            return;
        }
        static FED_BYTES: [u8; 256 * 1024] = [0; 256 * 1024];
        let fed = crate::shadow::Shadow::test_fed(&FED_BYTES);
        let mut other_bytes = vec![0u8; 64 * 1024];
        let other_start = other_bytes.as_ptr() as u64;
        let other_obj = title_buffer_at(&mut other_bytes);
        let other_res = other_obj.as_raw() as usize;
        let other = crate::shadow::Shadow::register_barrier_feed(other_res, other_start, other_bytes.len() as u64, false);

        // `allow_grids = false` still rejects fed heaps.
        let (before_src, _) = copy_scopes(Wait::CopyBefore, false).unwrap();
        assert!(!copy_allows(&fed, before_src));

        let fed_start = fed.span().0;
        let mut fed_resources = vec![fed.buffer.as_raw() as usize];
        let other_raw = other.buffer.as_raw() as usize;
        for step in 0..3 {
            if step == 1 {
                let (a1, _, _) = fed.on_element(fed_start + 4, 12).expect("alias 1");
                fed_resources.push(a1.as_raw() as usize);
            } else if step == 2 {
                let (a2, _, _) = fed.on_element(fed_start + 8, 12).expect("alias 2");
                fed_resources.push(a2.as_raw() as usize);
            }

            // Explicit OFF emits a global barrier.
            let (list, log) = mock_host_list();
            copy_buffers_with(&list, Wait::CopyBefore, &fed, &other, true, false);
            copy_buffers_with(&list, Wait::CopyAfter, &fed, &other, true, false);
            log.assert_no_failures();
            {
                let ops = log.ops.lock().unwrap();
                assert_eq!(ops.len(), 2);
                assert!(ops.iter().all(|op| matches!(op, MockListPixOp::Global(_))), "{ops:?}");
            }

            // ON emits per-buffer barriers covering primary + all initialized aliases + other.
            let (list, log) = mock_host_list();
            copy_buffers_with(&list, Wait::CopyBefore, &fed, &other, true, true);
            copy_buffers_with(&list, Wait::CopyAfter, &fed, &other, true, true);
            copy_buffers_with(&list, Wait::CopyBefore, &fed, &fed, true, true);
            copy_buffers_with(&list, Wait::CopyBetween, &fed, &fed, true, true);
            copy_buffers_with(&list, Wait::CopyAfter, &fed, &fed, true, true);
            log.assert_no_failures();
            let (before_src, before_dst) = copy_scopes(Wait::CopyBefore, false).unwrap();
            let (after_src, after_dst) = copy_scopes(Wait::CopyAfter, false).unwrap();
            let (self_before, _) = copy_scopes(Wait::CopyBefore, true).unwrap();
            let (self_between, _) = copy_scopes(Wait::CopyBetween, true).unwrap();
            let (self_after, _) = copy_scopes(Wait::CopyAfter, true).unwrap();
            let mut expected = Vec::new();
            for &raw in &fed_resources { expected.push(MockListPixOp::BufferBarrier(raw, before_src)); }
            expected.push(MockListPixOp::BufferBarrier(other_raw, before_dst.unwrap()));
            for &raw in &fed_resources { expected.push(MockListPixOp::BufferBarrier(raw, after_src)); }
            expected.push(MockListPixOp::BufferBarrier(other_raw, after_dst.unwrap()));
            for &raw in &fed_resources { expected.push(MockListPixOp::BufferBarrier(raw, self_before)); }
            for &raw in &fed_resources { expected.push(MockListPixOp::BufferBarrier(raw, self_between)); }
            for &raw in &fed_resources { expected.push(MockListPixOp::BufferBarrier(raw, self_after)); }
            assert_eq!(*log.ops.lock().unwrap(), expected);

            // Live copy_buffers respects LARP_NARROW_FED_BARRIERS.
            let (list, log) = mock_host_list();
            copy_buffers(&list, Wait::CopyBefore, &fed, &fed);
            log.assert_no_failures();
            let ops = log.ops.lock().unwrap();
            if narrow_buffers() && narrow_fed_barriers() {
                let expected_live: Vec<MockListPixOp> = fed_resources
                    .iter()
                    .map(|&raw| MockListPixOp::BufferBarrier(raw, self_before))
                    .collect();
                assert_eq!(*ops, expected_live);
            } else {
                assert!(matches!(ops.as_slice(), [MockListPixOp::Global(_)]), "{ops:?}");
            }
        }
        crate::shadow::unregister(other_res, other_start);
    }

    #[test]
    fn narrow_fed_barriers_defaults_on_and_honors_off_switch() {
        assert!(narrow_fed_barriers_from(None));
        assert!(narrow_fed_barriers_from(Some(true)));
        assert!(!narrow_fed_barriers_from(Some(false)));
        assert_eq!(
            narrow_fed_barriers(),
            larp_core::switch::asked("LARP_NARROW_FED_BARRIERS").unwrap_or(true)
        );
    }

    #[test]
    fn lazy_barriers_finish_side_keeps_native_sync_none_unless_twin_in() {
        let none_side = (LAYOUT_COMMON, ACCESS_NO_ACCESS, SYNC_NONE);
        // Lazy mode without twin_in preserves native SYNC_NONE + ACCESS_NO_ACCESS.
        assert_eq!(finish_side_with(none_side, false), ((LAYOUT_COMMON, ACCESS_NO_ACCESS, SYNC_NONE), true));
        // Default mode (or lazy mode with twin_in) widens defined SYNC_NONE to SYNC_ALL + ACCESS_COMMON.
        assert_eq!(finish_side_with(none_side, true), ((LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL), true));
        assert_eq!(finish_side(none_side), ((LAYOUT_COMMON, ACCESS_COMMON, SYNC_ALL), true));
        // UNDEFINED discard stays SYNC_NONE in both modes.
        let undef = (LAYOUT_UNDEFINED, ACCESS_NO_ACCESS, SYNC_NONE);
        assert_eq!(finish_side_with(undef, false), (undef, true));
        assert_eq!(finish_side_with(undef, true), (undef, true));
        // Non-terminal sync passes through unchanged.
        let normal = (LAYOUT_RENDER_TARGET, ACCESS_RENDER_TARGET, SYNC_RENDER_TARGET);
        assert_eq!(finish_side_with(normal, false), (normal, false));
        assert_eq!(finish_side_with(normal, true), (normal, false));
    }

    #[test]
    fn lazy_barriers_split_narrows_matched_and_widens_unmatched() {
        let begin = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_SPLIT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
        };
        let end = Global {
            sync: [SYNC_SPLIT, SYNC_ALL_SHADING],
            access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
        };

        // LARP_LAZY_BARRIERS=1: matched begin + end emits narrow [saved_before, end_after].
        let mut lazy_read = Read { lazy: true, ..Read::default() };
        lazy_read.take_buffer(begin, false);
        assert!(lazy_read.kept.is_empty(), "split begin must be dropped as a no-op");
        lazy_read.take_buffer(end, false);
        lazy_read.normalize_globals();
        assert_eq!(
            lazy_read.kept,
            [Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            }]
        );

        // Unmatched / cross-list end falls back safely to SYNC_ALL + ACCESS_COMMON.
        let mut unmatched = Read { lazy: true, ..Read::default() };
        unmatched.take_buffer(end, false);
        unmatched.normalize_globals();
        assert_eq!(
            unmatched.kept,
            [Global { sync: [SYNC_ALL, SYNC_ALL_SHADING], access: [ACCESS_COMMON, ACCESS_COMMON] }]
        );

        // LARP_LAZY_BARRIERS=0: unchanged — both halves fall back to FULL.
        let mut eager_read = Read { lazy: false, ..Read::default() };
        eager_read.take_buffer(begin, false);
        eager_read.take_buffer(end, false);
        assert_eq!(eager_read.kept, [FULL, FULL]);
    }

    #[test]
    fn lazy_barriers_coalesce_back_to_back_title_groups_and_soft_boundary() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};

        let make_group = |record: &BufferRecord| Group {
            kind: GROUP_BUFFER,
            count: 1,
            records: std::ptr::from_ref(record).cast(),
        };
        let r1 = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let r2 = BufferRecord {
            sync: [SYNC_COPY, SYNC_ALL_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let g1 = make_group(&r1);
        let g2 = make_group(&r2);

        // Lazy mode: back-to-back title_groups coalesce into 1 deduplicated flush.
        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);
        list.pending_barriers.compiler = true;
        title_groups(&list, 1, std::ptr::from_ref(&g1).cast());
        title_groups(&list, 1, std::ptr::from_ref(&g2).cast());
        title_groups(&list, 1, std::ptr::from_ref(&g1).cast());
        {
            let ops = log.ops.lock().unwrap();
            assert!(
                !ops.iter().any(|op| matches!(op, MockListPixOp::Barrier(_) | MockListPixOp::Global(_))),
                "barriers must remain deferred across back-to-back calls: {ops:?}"
            );
        }
        flush(&list);
        log.assert_no_failures();
        assert_eq!(
            *log.ops.lock().unwrap(),
            [
                MockListPixOp::Global(Global { sync: r1.sync, access: r1.access }),
                MockListPixOp::Global(Global { sync: r2.sync, access: r2.access }),
            ],
            "3 deferred calls (g1, g2, g1) must coalesce into 2 deduplicated globals"
        );

        // Eager control (LARP_LAZY_BARRIERS=0): 3 calls emit 3 Global barriers immediately.
        let (mut eager, eager_log) = mock_host_list();
        eager.pending_barriers = Pending::with_lazy(false);
        title_groups(&eager, 1, std::ptr::from_ref(&g1).cast());
        title_groups(&eager, 1, std::ptr::from_ref(&g2).cast());
        title_groups(&eager, 1, std::ptr::from_ref(&g1).cast());
        eager_log.assert_no_failures();
        assert_eq!(
            *eager_log.ops.lock().unwrap(),
            [
                MockListPixOp::Global(Global { sync: r1.sync, access: r1.access }),
                MockListPixOp::Global(Global { sync: r2.sync, access: r2.access }),
                MockListPixOp::Global(Global { sync: r1.sync, access: r1.access }),
            ]
        );
    }

    #[test]
    fn fed_heap_owned_pair_and_emit_run_narrow_with_aliases_only_when_enabled() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
        if crate::host::host().is_none() {
            return;
        }
        static FED_BYTES: [u8; 256 * 1024] = [0; 256 * 1024];
        let fed = crate::shadow::Shadow::test_fed(&FED_BYTES);
        let mut other_bytes = vec![0u8; 64 * 1024];
        let other_start = other_bytes.as_ptr() as u64;
        let other_obj = title_buffer_at(&mut other_bytes);
        let other_res = other_obj.as_raw() as usize;
        let other = crate::shadow::Shadow::register_barrier_feed(other_res, other_start, other_bytes.len() as u64, false);

        let fed_start = fed.span().0;
        let mut fed_resources = vec![fed.buffer.as_raw() as usize];
        let other_raw = other.buffer.as_raw() as usize;
        let (before_src, before_dst) = copy_scopes(Wait::CopyBefore, false).unwrap();
        let (after_src, after_dst) = copy_scopes(Wait::CopyAfter, false).unwrap();
        for step in 0..3 {
            if step == 1 {
                let (a1, _, _) = fed.on_element(fed_start + 4, 12).expect("alias 1");
                fed_resources.push(a1.as_raw() as usize);
            } else if step == 2 {
                let (a2, _, _) = fed.on_element(fed_start + 8, 12).expect("alias 2");
                fed_resources.push(a2.as_raw() as usize);
            }
            let raw_pair = || {
                [
                    CopySide::whole(fed.buffer.as_raw() as usize),
                    CopySide::whole(other.buffer.as_raw() as usize),
                ]
            };

            // Explicit OFF (`allow_grids = false`): owned_pair leaves targets None -> global waits.
            let off_pair = owned_pair_with(raw_pair(), &fed, &other, true, false);
            assert!(off_pair[0].target.is_none() && off_pair[1].target.is_none());
            assert!(off_pair[0].aliases.is_empty() && off_pair[1].aliases.is_empty());
            let (list, log) = mock_host_list();
            emit_run(&list, Wait::CopyBefore, &off_pair);
            finish_run(&list, &off_pair);
            log.assert_no_failures();
            {
                let ops = log.ops.lock().unwrap();
                assert_eq!(ops.len(), 2);
                assert!(ops.iter().all(|op| matches!(op, MockListPixOp::Global(_))), "{ops:?}");
            }

            // ON (`allow_grids = true`): owned_pair attaches primary + all initialized grid aliases.
            let mut on_pair = owned_pair_with(raw_pair(), &fed, &other, true, true);
            assert!(on_pair[0].target.is_some() && on_pair[1].target.is_some());
            assert_eq!(on_pair[0].aliases.len(), step);
            assert!(on_pair[1].aliases.is_empty());
            let (list, log) = mock_host_list();
            emit_run(&list, Wait::CopyBefore, &on_pair);
            finish_run(&list, &on_pair);
            log.assert_no_failures();
            let mut expected = Vec::new();
            for &raw in &fed_resources { expected.push(MockListPixOp::BufferBarrier(raw, before_src)); }
            expected.push(MockListPixOp::BufferBarrier(other_raw, before_dst.unwrap()));
            let expected_before = expected.clone();
            for &raw in &fed_resources { expected.push(MockListPixOp::BufferBarrier(raw, after_src)); }
            expected.push(MockListPixOp::BufferBarrier(other_raw, after_dst.unwrap()));
            assert_eq!(*log.ops.lock().unwrap(), expected);

            // Duplicate resource pointers in aliases are deduplicated in emit_run.
            on_pair[0].aliases.push(fed.buffer.clone());
            let (list, log) = mock_host_list();
            emit_run(&list, Wait::CopyBefore, &on_pair);
            log.assert_no_failures();
            assert_eq!(*log.ops.lock().unwrap(), expected_before);

            // Live owned_pair matches LARP_NARROW_FED_BARRIERS.
            let live_pair = owned_pair(raw_pair(), &fed, &other);
            assert_eq!(live_pair[0].target.is_some(), narrow_buffers() && narrow_fed_barriers());
            assert_eq!(live_pair[0].aliases.len(), if narrow_buffers() && narrow_fed_barriers() { step } else { 0 });
        }
        crate::shadow::unregister(other_res, other_start);
    }

    #[test]
    fn fed_heap_compute_copy_narrows_with_aliases_only_when_enabled() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
        if crate::host::host().is_none() {
            return;
        }
        static FED_BYTES: [u8; 256 * 1024] = [0; 256 * 1024];
        let fed = crate::shadow::Shadow::test_fed(&FED_BYTES);
        let mut other_bytes = vec![0u8; 64 * 1024];
        let other_start = other_bytes.as_ptr() as u64;
        let other_obj = title_buffer_at(&mut other_bytes);
        let other_res = other_obj.as_raw() as usize;
        let other = crate::shadow::Shadow::register_barrier_feed(other_res, other_start, other_bytes.len() as u64, false);

        let fed_start = fed.span().0;
        let mut fed_resources = vec![fed.buffer.as_raw() as usize];
        let other_raw = other.buffer.as_raw() as usize;
        let [before_src, before_dst] = compute_scopes();
        let [after_src, after_dst] = compute_scopes().map(|mut g| {
            g.sync.reverse();
            g.access.reverse();
            g
        });
        for step in 0..3 {
            if step == 1 {
                let (a1, _, _) = fed.on_element(fed_start + 4, 12).expect("alias 1");
                fed_resources.push(a1.as_raw() as usize);
            } else if step == 2 {
                let (a2, _, _) = fed.on_element(fed_start + 8, 12).expect("alias 2");
                fed_resources.push(a2.as_raw() as usize);
            }

            // Explicit OFF rejects fed heaps in compute_allowed_with.
            assert!(!compute_allowed_with(&fed, &other, false));
            assert!(!compute_allowed_with(&other, &fed, false));

            // ON allows fed heaps and compute_edge_with emits primary + grid aliases + other.
            assert!(compute_allowed_with(&fed, &other, true));
            assert!(compute_allowed_with(&other, &fed, true));
            let (list, log) = mock_host_list();
            compute_edge_with(&list, &fed, &other, false, true);
            compute_edge_with(&list, &fed, &other, true, true);
            log.assert_no_failures();
            let mut expected = Vec::new();
            for &raw in &fed_resources { expected.push(MockListPixOp::BufferBarrier(raw, before_src)); }
            expected.push(MockListPixOp::BufferBarrier(other_raw, before_dst));
            for &raw in &fed_resources { expected.push(MockListPixOp::BufferBarrier(raw, after_src)); }
            expected.push(MockListPixOp::BufferBarrier(other_raw, after_dst));
            assert_eq!(*log.ops.lock().unwrap(), expected);

            // Live compute_allowed matches LARP_NARROW_FED_BARRIERS.
            assert_eq!(compute_allowed(&fed, &other), narrow_fed_barriers());
            assert_eq!(compute_allowed(&other, &fed), narrow_fed_barriers());
        }
        crate::shadow::unregister(other_res, other_start);
    }

    /// vanya890's case on #1172: the pair is made, then the title's next view
    /// is off the grids there are. The pair cannot name the new buffer; the
    /// list answers for it at its submission ([`grid_made_since`]).
    #[test]
    fn a_grid_buffer_placed_behind_a_copy_pair_is_seen_at_the_lists_submission() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
        use std::sync::atomic::Ordering::Relaxed;
        // The count alone decides, whatever other tests place meanwhile.
        let pending = Pending::default();
        pending.grids_at.store(5, Relaxed);
        assert!(!pending.grid_made_since(5));
        assert!(pending.grid_made_since(6));
        // Begun while a buffer was being placed: alone whatever the count is then.
        pending.grids_at.store(u64::MAX, Relaxed);
        assert!(pending.grid_made_since(5) && pending.grid_made_since(6));
        if crate::host::host().is_none() {
            return;
        }
        static FED_BYTES: [u8; 256 * 1024] = [0; 256 * 1024];
        let fed = crate::shadow::Shadow::test_fed(&FED_BYTES);
        let mut other_bytes = vec![0u8; 64 * 1024];
        let other_start = other_bytes.as_ptr() as u64;
        let other_obj = title_buffer_at(&mut other_bytes);
        let other_res = other_obj.as_raw() as usize;
        let other = crate::shadow::Shadow::register_barrier_feed(other_res, other_start, other_bytes.len() as u64, false);
        let start = fed.span().0;
        let raw_pair = || [CopySide::whole(fed.buffer.as_raw() as usize), CopySide::whole(other.buffer.as_raw() as usize)];
        let (first, _, _) = fed.on_element(start + 4, 12).expect("first grid buffer");

        // A recording begins behind the first placing: its pair names that buffer.
        let (list, log) = mock_host_list();
        list.pending_barriers.clear();
        let began = list.pending_barriers.grids_at.load(Relaxed);
        assert!(began >= 1 && !list.pending_barriers.grid_made_since(began));
        let pair = owned_pair_with(raw_pair(), &fed, &other, true, true);
        assert_eq!(pair[0].aliases.iter().map(|a| a.as_raw()).collect::<Vec<_>>(), [first.as_raw()]);
        emit_run(&list, Wait::CopyBefore, &pair);

        // The second buffer is placed with the pair made and its first wait recorded.
        let (second, _, _) = fed.on_element(start + 8, 12).expect("second grid buffer");
        assert_ne!(second.as_raw(), first.as_raw());
        finish_run(&list, &pair);
        log.assert_no_failures();
        let named_second = log.ops.lock().unwrap().iter().any(|op| {
            matches!(op, MockListPixOp::BufferBarrier(raw, _) if *raw == second.as_raw() as usize)
        });
        assert!(!named_second, "neither wait of the pair can name a buffer placed behind it");
        // So the list runs in a call of its own, with the switch on.
        assert!(list.pending_barriers.grid_made_since(crate::shadow::grids_begun()));
        assert_eq!(grid_made_since(&list), narrow_fed_barriers());

        // The next recording begins behind both: it shares its call again.
        list.pending_barriers.clear();
        let began = list.pending_barriers.grids_at.load(Relaxed);
        assert!(began >= 2 && !list.pending_barriers.grid_made_since(began));
        let pair = owned_pair_with(raw_pair(), &fed, &other, true, true);
        assert_eq!(pair[0].aliases.len(), 2);
        crate::shadow::unregister(other_res, other_start);
    }

    /// Run alone with LARP_D3D12_DEBUG=1 and Windows Graphics Tools: the
    /// narrowed waits of a fed heap with grid buffers, one of them placed
    /// between the two waits of a copy and one between the two edges of a
    /// compute copy, and the bytes written through the heap's own buffer read
    /// back through two grid buffers behind the wait. Then the same with a
    /// grid buffer no wait names ([`read_past_waits_that_lack_the_grid`]).
    #[test]
    #[ignore = "requires hardware D3D12 enhanced barriers and LARP_D3D12_DEBUG=1; run in isolation"]
    fn fed_heap_grid_barriers_on_hardware() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping: no supported host");
            return;
        };
        let debug = scope_hardware_test::Callback::strict(host).expect("enable LARP_D3D12_DEBUG=1");
        static FED_BYTES: [u8; 256 * 1024] = [0; 256 * 1024];
        static OTHER_BYTES: [u8; 64 * 1024] = [0; 64 * 1024];
        let fed = crate::shadow::Shadow::test_fed(&FED_BYTES);
        let other = crate::shadow::Shadow::test_fed(&OTHER_BYTES);
        let start = fed.span().0;
        const LEN: usize = 4096;
        let pool = crate::hostmem::Pool::Bind;
        let (up, data) = host.shared_buffer(pool, LEN as u64).expect("source bytes");
        let (back, landed) = host.shared_buffer(pool, 2 * LEN as u64).expect("read back");
        let pattern: Vec<u8> = (0..LEN).map(|i| (i * 7 + 3) as u8).collect();
        // SAFETY: the mapped buffer has LEN bytes.
        unsafe { std::ptr::copy_nonoverlapping(pattern.as_ptr(), data, LEN) };
        let (first, at_first, _) = fed.on_element(start + 4, 12).expect("first grid buffer");
        // Start recording after the first alias exists, then capture the pair.
        let list = host.new_list().expect("direct list");
        let before = crate::shadow::grids_begun();
        // SAFETY: an open list; live buffers held until the synchronous submission returns.
        unsafe { list.list.CopyBufferRegion(&other.buffer, 0, &up, 0, LEN as u64) };
        let pair = owned_pair_with(
            [
                CopySide::whole(other.buffer.as_raw() as usize),
                CopySide::whole(fed.buffer.as_raw() as usize),
            ],
            &other,
            &fed,
            true,
            true,
        );
        assert!(
            pair.iter().all(|side| side.target.is_some()),
            "exercise the captured narrow pair",
        );
        assert_eq!(pair[1].aliases.len(), 1, "only the first alias is captured");
        assert_eq!(pair[1].aliases[0].as_raw(), first.as_raw());
        emit_run(&list, Wait::CopyBefore, &pair);
        // SAFETY: as above.
        unsafe { list.list.CopyBufferRegion(&fed.buffer, 0, &other.buffer, 0, LEN as u64) };
        // Placed after pair capture and its leading wait: the trailing wait must
        // use the captured pair, not re-enumerate and silently include this alias.
        let (second, at_second, _) = fed.on_element(start + 8, 12).expect("second grid buffer");
        assert!(
            !pair[1].aliases.iter().any(|alias| alias.as_raw() == second.as_raw()),
            "the second alias must remain absent from both captured edges",
        );
        assert!(
            grid_made_since(&list),
            "the list must be isolated after the late alias publication",
        );
        finish_run(&list, &pair);
        // SAFETY: as above; each grid buffer shows the heap's bytes from the place `on_element` gave.
        unsafe {
            list.list.CopyBufferRegion(&back, 0, &first, at_first, (LEN - 4) as u64);
            list.list.CopyBufferRegion(&back, LEN as u64, &second, at_second, (LEN - 8) as u64);
        }
        compute_edge_with(&list, &other, &fed, false, true);
        // Placed between the two edges of a compute copy.
        let third = fed.on_element(start + 3 * 65536 + 4, 12).map(|g| g.0);
        compute_edge_with(&list, &other, &fed, true, true);
        assert!(crate::shadow::grids_begun() > before);
        list.close();
        host.execute(&[&list]);
        // SAFETY: synchronous submission returned and the device is live.
        unsafe { host.device.GetDeviceRemovedReason() }.expect("submission completed");
        debug.assert_no_warnings();
        // SAFETY: the mapped buffer has 2 * LEN bytes, written before the submission returned.
        let read = unsafe { std::slice::from_raw_parts(landed, 2 * LEN) };
        assert_eq!(&read[..LEN - 4], &pattern[4..], "through the first grid buffer");
        assert_eq!(&read[LEN..2 * LEN - 8], &pattern[8..], "through the second grid buffer");
        eprintln!("fed heap grid barriers: {} grid buffers, bytes read through two of them", 2 + usize::from(third.is_ok()));
        for compute in [false, true] {
            read_past_waits_that_lack_the_grid(host, compute);
            debug.assert_no_warnings();
        }
    }

    /// vanya890's second look at #1172: a copy into a fed heap with the waits
    /// a title's copy gets, and a grid buffer placed behind the copy, which
    /// neither wait names. The pair is captured ahead of the copy and the
    /// closing wait is the captured pair's ([`owned_pair`], [`before_copy`],
    /// [`flush_work`]; [`CopyEnd::Mixed`] closes with its pair the same way).
    /// With `compute` it is the dispatch of the compute copy between its two
    /// edges, and the buffer is placed behind the second. The bytes are read
    /// through the new buffer in the same list, and as the control by a list
    /// in an `ExecuteCommandLists` call of its own.
    ///
    /// The enhanced barriers specification covers the control outright
    /// ("Resource Aliasing": buffers accessed in separate scopes need no
    /// barrier). On the read in the same list it has no sentence of its own;
    /// two of its rules together cover it. The closing wait names the written
    /// buffer, so it flushes the write, and it holds back `SYNC_ALL`, which is
    /// all later work whatever it reads through; and the read is the new
    /// buffer's first access in the scope, which needs no barrier
    /// ("Barrier-Free Access"). [`grid_made_since`] relies on that, so both
    /// reads count here.
    fn read_past_waits_that_lack_the_grid(host: &crate::host::Host, compute: bool) {
        const LEN: usize = 4096;
        const READ: usize = LEN - 4;
        let fed = crate::shadow::Shadow::test_fed(vec![0u8; 256 * 1024].leak());
        let other = crate::shadow::Shadow::test_fed(vec![0u8; 64 * 1024].leak());
        let pool = crate::hostmem::Pool::Bind;
        let (up, data) = host.shared_buffer(pool, LEN as u64).expect("source bytes");
        let (back, landed) = host.shared_buffer(pool, 2 * LEN as u64).expect("read back");
        let step = if compute { 11 } else { 13 };
        let pattern: Vec<u8> = (0..LEN).map(|i| (i * step + 5) as u8).collect();
        // SAFETY: the mapped buffer has LEN bytes.
        unsafe { std::ptr::copy_nonoverlapping(pattern.as_ptr(), data, LEN) };
        let mut list = host.new_list().expect("direct list");
        // Batches its copies, as with LARP_BATCH_COPY_BARRIERS=1.
        list.pending_barriers = Pending::with_copies(false, true);
        list.pending_barriers.clear();
        // SAFETY: an open list; live buffers held until the synchronous submission returns.
        unsafe { list.list.CopyBufferRegion(&other.buffer, 0, &up, 0, LEN as u64) };
        if compute {
            assert!(
                crate::direct_stream_ops::ComputeCopyEngine::record(
                    &list,
                    host,
                    (&other, other.span().0),
                    (&fed, fed.span().0),
                    LEN as u64
                ),
                "the compute copy takes a fed heap (LARP_NARROW_FED_BARRIERS is on unless set to 0)"
            );
        } else {
            let sides = [CopySide::whole(other.buffer.as_raw() as usize), CopySide::whole(fed.buffer.as_raw() as usize)];
            assert!(before_copy(&list, Some(owned_pair_with(sides, &other, &fed, true, true))));
            // SAFETY: as above.
            unsafe { list.list.CopyBufferRegion(&fed.buffer, 0, &other.buffer, 0, LEN as u64) };
        }
        let (late, at, _) = fed.on_element(fed.span().0 + 4, 12).expect("grid buffer");
        if !compute {
            let work = list.pending_barriers.work.as_ref().expect("batching enabled");
            {
                let run = work.copies.lock().unwrap();
                assert_eq!(run.len(), 2);
                assert!(run.iter().all(|side| side.target.is_some() && side.aliases.is_empty()), "the closing wait lacks the buffer");
            }
            flush_work(&list);
        }
        // The list would run in a call of its own.
        assert!(list.pending_barriers.grid_made_since(crate::shadow::grids_begun()));
        // SAFETY: as above; the grid buffer shows the heap's bytes from the place `on_element` gave.
        unsafe { list.list.CopyBufferRegion(&back, 0, &late, at, READ as u64) };
        list.close();
        let control = host.new_list().expect("direct list");
        // SAFETY: as above.
        unsafe { control.list.CopyBufferRegion(&back, LEN as u64, &late, at, READ as u64) };
        control.close();
        host.execute(&[&list]);
        host.execute(&[&control]);
        // SAFETY: both synchronous submissions returned and the device is live.
        unsafe { host.device.GetDeviceRemovedReason() }.expect("submissions completed");
        // SAFETY: the mapped buffer has 2 * LEN bytes, written before the submissions returned.
        let read = unsafe { std::slice::from_raw_parts(landed, 2 * LEN) };
        assert_eq!(&read[LEN..LEN + READ], &pattern[4..], "from another ExecuteCommandLists call, compute {compute}");
        assert_eq!(&read[..READ], &pattern[4..], "in the same list, compute {compute}");
        let by = if compute { "a dispatch" } else { "a copy" };
        eprintln!("bytes written by {by} read through a grid buffer no wait names: in the same list and in a call of its own");
    }

    #[test]
    fn lazy_barriers_dirty_stages_elides_clean_and_preserves_dirty() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};

        let make_group = |record: &BufferRecord| Group {
            kind: GROUP_BUFFER,
            count: 1,
            records: std::ptr::from_ref(record).cast(),
        };
        let count_barriers = |log: &crate::host::pix_test_support::MockListLog| {
            log.ops
                .lock()
                .unwrap()
                .iter()
                .filter(|op| matches!(op, MockListPixOp::Barrier(_) | MockListPixOp::Global(_)))
                .count()
        };

        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);

        // 1. Fresh list starts at DIRTY_ALL: FULL barrier is emitted and clears dirty_stages to 0.
        let full_rec = BufferRecord {
            sync: [SYNC_ALL, SYNC_ALL],
            access: [ACCESS_COMMON, ACCESS_COMMON],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let full_g = make_group(&full_rec);
        title_groups(&list, 1, std::ptr::from_ref(&full_g).cast());
        assert!(list.after_full_barrier.load(std::sync::atomic::Ordering::Relaxed));
        flush(&list);
        assert_eq!(count_barriers(&log), 1);

        // 2. With dirty_stages == 0, a pure global COMPUTE -> ALL_SHADING barrier is elided.
        let compute_rec = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let compute_g = make_group(&compute_rec);
        title_groups(&list, 1, std::ptr::from_ref(&compute_g).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 1, "clean stage barrier must be elided");

        // 3. Draw marks DIRTY_DRAW: compute barrier still elided, render-target barrier preserved.
        mark_dirty(&list, DIRTY_DRAW);
        assert!(!list.after_full_barrier.load(std::sync::atomic::Ordering::Relaxed));
        title_groups(&list, 1, std::ptr::from_ref(&compute_g).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 1, "compute still clean after draw");

        let rt_rec = BufferRecord {
            sync: [SYNC_RENDER_TARGET, SYNC_ALL_SHADING],
            access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let rt_g = make_group(&rt_rec);
        title_groups(&list, 1, std::ptr::from_ref(&rt_g).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 2, "dirty render-target barrier must be preserved");

        // 4. Compute dispatch marks DIRTY_COMPUTE_SHADING: compute barrier is now preserved.
        mark_dirty(&list, DIRTY_COMPUTE_SHADING);
        title_groups(&list, 1, std::ptr::from_ref(&compute_g).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 3, "dirty compute barrier must be preserved");
        log.assert_no_failures();
    }

    #[test]
    fn lazy_barriers_never_elide_layout_changing_or_undefined_texture_transitions() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
        use crate::resource::copyback_tests::host_texture;

        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);
        let lazy = list.pending_barriers.lazy.as_ref().unwrap();
        // Force all dirty slots to 0 (as after a flushed FULL barrier with no intervening GPU work).
        lazy.clear_all_dirty();

        let tex_a = host_texture();
        let tex_b = host_texture();
        let layout_change = Texture {
            sync: [SYNC_RENDER_TARGET, SYNC_ALL_SHADING],
            access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
            resource: tex_a.texture.as_raw(),
            sub: WHOLE,
            flags: 0,
        };
        let undefined_discard = Texture {
            sync: [SYNC_NONE, SYNC_RENDER_TARGET],
            access: [ACCESS_NO_ACCESS, ACCESS_RENDER_TARGET],
            layout: [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET],
            resource: tex_b.texture.as_raw(),
            sub: WHOLE,
            flags: 1,
        };
        {
            let mut batch = lazy.queue.lock().unwrap();
            batch.globals.push(Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            });
            batch.textures.push(layout_change);
            batch.textures.push(undefined_discard);
            lazy.non_empty.store(true, std::sync::atomic::Ordering::Relaxed);
        }

        flush(&list);
        log.assert_no_failures();
        // Clean global was elided, leaving the 2 texture transitions recorded in 1 Barrier call.
        assert_eq!(*log.ops.lock().unwrap(), [MockListPixOp::Barrier(2)]);
    }

    #[test]
    fn lazy_barriers_per_consumer_narrow_clearing_and_elision() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};

        let make_group = |record: &BufferRecord| Group {
            kind: GROUP_BUFFER,
            count: 1,
            records: std::ptr::from_ref(record).cast(),
        };
        let count_barriers = |log: &crate::host::pix_test_support::MockListLog| {
            log.ops
                .lock()
                .unwrap()
                .iter()
                .filter(|op| matches!(op, MockListPixOp::Barrier(_) | MockListPixOp::Global(_)))
                .count()
        };

        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);
        let lazy = list.pending_barriers.lazy.as_ref().unwrap();
        lazy.clear_all_dirty();

        // Compute dispatch dirties COMPUTE across all 4 consumer classes.
        mark_dirty(&list, DIRTY_COMPUTE_SHADING);

        // 1. Narrow COMPUTE/UAV -> ALL_SHADING/SRV does NOT cover ALL_SHADING/UAV.
        let cs_to_srv = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let cs_to_uav = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_UNORDERED_ACCESS],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let g_srv = make_group(&cs_to_srv);
        let g_uav = make_group(&cs_to_uav);
        title_groups(&list, 1, std::ptr::from_ref(&g_srv).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 1);

        // UAV->UAV must NOT be falsely elided after UAV->SRV.
        title_groups(&list, 1, std::ptr::from_ref(&g_uav).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 2, "UAV->UAV must not be elided after narrow UAV->SRV");

        // Full shading access mask drains COMPUTE for SHADING only.
        let cs_to_shading = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [
                ACCESS_UNORDERED_ACCESS,
                0x1 | ACCESS_STREAM_OUTPUT
                    | ACCESS_SHADER_RESOURCE
                    | ACCESS_CONSTANT_BUFFER
                    | ACCESS_UNORDERED_ACCESS,
            ],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let g_shading = make_group(&cs_to_shading);
        title_groups(&list, 1, std::ptr::from_ref(&g_shading).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 3);

        // 2. Redundant COMPUTE/UAV -> ALL_SHADING is now elided (SHADING clean).
        title_groups(&list, 1, std::ptr::from_ref(&g_shading).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 3, "redundant shading barrier must be elided");

        // 3. COMPUTE/UAV -> EXECUTE_INDIRECT/INDIRECT_ARGUMENT is STILL dirty in INDIRECT slot -> preserved.
        let cs_to_indirect = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let g_indirect = make_group(&cs_to_indirect);
        title_groups(&list, 1, std::ptr::from_ref(&g_indirect).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 4, "indirect consumer must not be cleared by shading barrier");

        // 4. Redundant COMPUTE -> INDIRECT is now elided, while COMPUTE -> COPY is still preserved.
        title_groups(&list, 1, std::ptr::from_ref(&g_indirect).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 4, "redundant indirect barrier must be elided");

        // Narrow UAV->COPY_SOURCE must NOT elide UAV->COPY_DEST.
        let cs_to_copy_src = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let cs_to_copy_dst = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_DEST],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let g_copy_src = make_group(&cs_to_copy_src);
        let g_copy_dst = make_group(&cs_to_copy_dst);
        title_groups(&list, 1, std::ptr::from_ref(&g_copy_src).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 5, "copy consumer must remain dirty until drained");
        title_groups(&list, 1, std::ptr::from_ref(&g_copy_dst).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 6, "UAV->COPY_DEST must not be elided after narrow UAV->COPY_SOURCE");

        let cs_to_copy = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE | ACCESS_COPY_DEST],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let g_copy = make_group(&cs_to_copy);
        title_groups(&list, 1, std::ptr::from_ref(&g_copy).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 7);

        // 5. Redundant COMPUTE -> COPY is now elided, while COMPUTE -> RENDER_TARGET (OTHER) is still preserved.
        title_groups(&list, 1, std::ptr::from_ref(&g_copy).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 7, "redundant copy barrier must be elided");

        let cs_to_rt = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_RENDER_TARGET],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let g_rt = make_group(&cs_to_rt);
        title_groups(&list, 1, std::ptr::from_ref(&g_rt).cast());
        flush(&list);
        assert_eq!(count_barriers(&log), 8, "OTHER consumer must remain dirty until SYNC_ALL+COMMON");

        // 6. ACCESS_NO_ACCESS never clears dirty bits.
        assert_eq!(drained_producer_stages(SYNC_COMPUTE_SHADING, ACCESS_NO_ACCESS), 0);
        assert_eq!(covered_consumer_mask(SYNC_ALL, ACCESS_NO_ACCESS), 0);

        // 7. SYNC_COPY never clears DIRTY_RESOLVE; VS|PS|CS without RT never clears CONSUMER_SHADING;
        //    SRV|CBV|UAV without VB|SO never clears CONSUMER_SHADING.
        lazy.clear_all_dirty();
        mark_dirty(&list, DIRTY_RENDER_TARGET);
        let rt_to_copy = BufferRecord {
            sync: [DIRTY_RENDER_TARGET, SYNC_COPY],
            access: [ACCESS_RENDER_TARGET, ACCESS_COPY_SOURCE | ACCESS_COPY_DEST],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let rt_to_resolve = BufferRecord {
            sync: [DIRTY_RENDER_TARGET, DIRTY_RESOLVE],
            access: [ACCESS_RENDER_TARGET, ACCESS_RESOLVE_SOURCE | ACCESS_RESOLVE_DEST],
            resource: 0,
            offset: 0,
            size: u64::MAX,
        };
        let before_resolve = count_barriers(&log);
        let g_rt_copy = make_group(&rt_to_copy);
        let g_rt_resolve = make_group(&rt_to_resolve);
        title_groups(&list, 1, std::ptr::from_ref(&g_rt_copy).cast());
        flush(&list);
        title_groups(&list, 1, std::ptr::from_ref(&g_rt_resolve).cast());
        flush(&list);
        assert_eq!(
            count_barriers(&log),
            before_resolve + 2,
            "SYNC_COPY must not elide a subsequent SYNC_RESOLVE barrier"
        );
        assert_eq!(
            covered_consumer_mask(
                DIRTY_VERTEX_SHADING | DIRTY_PIXEL_SHADING | SYNC_COMPUTE_SHADING,
                ACCESS_COMMON,
            ) & (1 << CONSUMER_SHADING),
            0,
            "VS|PS|CS without RAYTRACING must not clear CONSUMER_SHADING"
        );
        assert_eq!(
            covered_consumer_mask(
                SYNC_ALL_SHADING,
                ACCESS_SHADER_RESOURCE | ACCESS_CONSTANT_BUFFER | ACCESS_UNORDERED_ACCESS,
            ) & (1 << CONSUMER_SHADING),
            0,
            "SRV|CBV|UAV without VERTEX_BUFFER|STREAM_OUTPUT must not clear CONSUMER_SHADING"
        );
        log.assert_no_failures();
    }

    #[test]
    fn execute_indirect_dirty_stages_scoped_by_kind() {
        // (Each with the fetch of its arguments.)
        assert_eq!(crate::draw::indirect_dirty_stages(2), DIRTY_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT);
        assert_eq!(crate::draw::indirect_dirty_stages(0), DIRTY_DRAW | SYNC_EXECUTE_INDIRECT);
        assert_eq!(crate::draw::indirect_dirty_stages(1), DIRTY_DRAW | SYNC_EXECUTE_INDIRECT);
        assert_eq!(crate::draw::indirect_dirty_stages(10), DIRTY_DRAW | SYNC_EXECUTE_INDIRECT);
        assert_eq!(DIRTY_DRAW & (DIRTY_RENDER_TARGET | DIRTY_DEPTH_STENCIL), DIRTY_RENDER_TARGET | DIRTY_DEPTH_STENCIL);
        assert_eq!(DIRTY_DRAW & DIRTY_COMPUTE_SHADING, 0);
        assert_eq!(crate::draw::indirect_dirty_stages(99), DIRTY_ALL);
    }

    /// The globals `log` holds, in the order they were recorded.
    fn globals_recorded(log: &crate::host::pix_test_support::MockListLog) -> Vec<Global> {
        use crate::host::pix_test_support::MockListPixOp;
        log.ops.lock().unwrap().iter().filter_map(|op| if let MockListPixOp::Global(g) = op { Some(*g) } else { None }).collect()
    }

    /// vanya890's first point on #1181: a draw reads its index buffer, an
    /// indirect execution fetches its arguments, and the title then gives the
    /// buffer to a compute shader's writes. The barrier names the read alone,
    /// a stage no work marked: it was taken for clean and dropped.
    #[test]
    fn a_barrier_behind_an_index_or_argument_read_is_recorded() {
        use crate::host::pix_test_support::mock_host_list;
        // (0x4: D3D12_BARRIER_ACCESS_INDEX_BUFFER.)
        let index_to_uav = [buffer([SYNC_INDEX_INPUT, SYNC_COMPUTE_SHADING], [0x4, ACCESS_UNORDERED_ACCESS])];
        let arguments_to_uav =
            [buffer([SYNC_EXECUTE_INDIRECT, SYNC_COMPUTE_SHADING], [ACCESS_INDIRECT_ARGUMENT, ACCESS_UNORDERED_ACCESS])];
        for (marks, entries) in
            [(DIRTY_DRAW, &index_to_uav), (crate::draw::indirect_dirty_stages(1), &arguments_to_uav)]
        {
            let (mut list, log) = mock_host_list();
            list.pending_barriers = Pending::with_lazy(true);
            // Behind a full barrier, then the draw.
            list.pending_barriers.lazy.as_ref().unwrap().clear_all_dirty();
            mark_dirty(&list, marks);
            let group = buffers(entries);
            title_groups(&list, 1, std::ptr::from_ref(&group).cast());
            flush(&list);
            let recorded = globals_recorded(&log);
            assert_eq!(recorded.len(), 1, "{:?} was dropped", entries[0].sync);
            assert!(recorded[0].sync[0] & (entries[0].sync[0] | SYNC_ALL) != 0);
            // Nothing ran since a full barrier: the same entry is clean.
            let (mut list, log) = mock_host_list();
            list.pending_barriers = Pending::with_lazy(true);
            list.pending_barriers.lazy.as_ref().unwrap().clear_all_dirty();
            title_groups(&list, 1, std::ptr::from_ref(&group).cast());
            flush(&list);
            assert!(globals_recorded(&log).is_empty());
        }
    }

    /// The upscalers move an input with [`title_transition`] and record
    /// their passes right behind it; the transition back follows. Neither
    /// may wait in the queue: the passes would run on the texture in the
    /// state before, and the two would be joined into no transition at all.
    #[test]
    fn a_transition_of_the_layers_own_leaves_nothing_queued() {
        use crate::host::pix_test_support::mock_host_list;
        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);
        wait(&list, Wait::WindowVisibility);
        assert!(list.pending_barriers.lazy_non_empty());
        assert!(globals_recorded(&log).is_empty());
        // (A null title resource has no texture and its entry is refused:
        // what is in the queue goes out all the same.)
        title_transition(&list, 0, u32::MAX, 0, 0x4);
        assert!(!list.pending_barriers.lazy_non_empty());
        assert_eq!(globals_recorded(&log).len(), 1);
    }

    /// With the switch off a title record is narrowed exactly as before the
    /// queue existed: a sync bit with no access of its own does not send it
    /// back to a global barrier.
    #[test]
    fn without_the_lazy_queue_a_buffer_scope_is_judged_as_before() {
        // Read by the pixel shader, the copy stage named along with it.
        let g = Global { sync: [SYNC_COMPUTE_SHADING, DIRTY_PIXEL_SHADING | SYNC_COPY], access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE] };
        assert!(buffer_access_for(g, false));
        assert!(!buffer_access_for(g, true));
        // (An opaque identity past the null page, never dereferenced.)
        let r = BufferRecord { sync: g.sync, access: g.access, resource: 0x10000, offset: 0, size: u64::MAX };
        assert_eq!(buffer_scope_for(r, false), Ok(g));
        assert_eq!(buffer_scope_for(r, true), Err(Fallback::Scope));
        let read = Global { sync: [DIRTY_PIXEL_SHADING | SYNC_COPY; 2], access: [ACCESS_SHADER_RESOURCE; 2] };
        assert!(merge_scope_for(read, read, false).is_some());
        assert!(merge_scope_for(read, read, true).is_none());
        // The stages only the queue's own barriers name stay refused without it.
        let non_pixel = Global { sync: [SYNC_NON_PIXEL_SHADING; 2], access: [ACCESS_SHADER_RESOURCE; 2] };
        assert!(buffer_access_for(non_pixel, true));
        assert!(!buffer_access_for(non_pixel, false));
    }

    /// A stage nothing marks is never clean, and a barrier that names none
    /// before it is an access boundary, not a wait.
    #[test]
    fn a_stage_no_work_marks_is_never_clean() {
        const NONE_RAN: [u32; CONSUMER_COUNT] = [0; CONSUMER_COUNT];
        // (D3D12_BARRIER_SYNC_VIDEO_DECODE, and a bit D3D12 has not given out.)
        for sync in [0x10_0000, 0x4000_0000, SYNC_SPLIT, SYNC_COMPUTE_SHADING | 0x10_0000] {
            assert_eq!(expand_sync_before(sync), DIRTY_ALL);
            assert!(!is_clean_for_consumers(sync, SYNC_COMPUTE_SHADING, [DIRTY_COPY; CONSUMER_COUNT], NONE_RAN));
            // But it settles nothing of the stages that are marked.
            assert_eq!(drained_producer_stages(sync & !SYNC_COMPUTE_SHADING, ACCESS_COMMON), 0);
        }
        for sync in [SYNC_INDEX_INPUT, SYNC_EXECUTE_INDIRECT] {
            assert_eq!(expand_sync_before(sync), sync);
            assert!(DIRTY_ALL & sync != 0);
            assert!(!is_clean_for_consumers(sync, SYNC_COMPUTE_SHADING, [DIRTY_ALL; CONSUMER_COUNT], NONE_RAN));
            assert!(is_clean_for_consumers(sync, SYNC_COMPUTE_SHADING, NONE_RAN, NONE_RAN));
        }
        assert!(DIRTY_DRAW & SYNC_INDEX_INPUT != 0);
        assert_eq!(expand_sync_before(SYNC_DRAW), DIRTY_DRAW);
        assert!(!is_clean_for_consumers(SYNC_NONE, SYNC_COMPUTE_SHADING, NONE_RAN, NONE_RAN));
        // A global that begins or ends an access stays in the batch, as a buffer barrier does.
        let mut globals = vec![Global { sync: [SYNC_NONE, SYNC_COMPUTE_SHADING], access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE] }];
        elide_clean_barriers(&mut globals, &mut Vec::new(), &[], NONE_RAN, NONE_RAN, &[]);
        assert_eq!(globals.len(), 1);
    }

    /// vanya890's second point on #1181: a dispatch writes a buffer, and the
    /// title passes it to the pixel shader's reads and from those on to the
    /// compute shader's reads, with no draw between. The second barrier is
    /// from a stage that did nothing, and is the only one that names the
    /// compute shader's read: it must be recorded with the first.
    #[test]
    fn a_read_pair_behind_a_write_passes_the_write_on() {
        use crate::host::pix_test_support::mock_host_list;
        let to_pixel = [buffer([SYNC_COMPUTE_SHADING, DIRTY_PIXEL_SHADING], [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE])];
        let on_to_compute = [buffer([DIRTY_PIXEL_SHADING, SYNC_COMPUTE_SHADING], [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE])];
        let (first, second) = (buffers(&to_pixel), buffers(&on_to_compute));
        let passes = |g: &Global| g.sync == [DIRTY_PIXEL_SHADING, SYNC_COMPUTE_SHADING];
        // In one batch, and with the first already recorded.
        for flush_between in [false, true] {
            let (mut list, log) = mock_host_list();
            list.pending_barriers = Pending::with_lazy(true);
            list.pending_barriers.lazy.as_ref().unwrap().clear_all_dirty();
            mark_dirty(&list, DIRTY_COMPUTE_SHADING);
            title_groups(&list, 1, std::ptr::from_ref(&first).cast());
            if flush_between {
                flush_lazy(&list);
            }
            title_groups(&list, 1, std::ptr::from_ref(&second).cast());
            flush(&list);
            let recorded = globals_recorded(&log);
            assert_eq!(recorded.len(), 2, "flushed between: {flush_between}: {recorded:?}");
            assert!(recorded.iter().any(passes));
        }
        // The same read pair with nothing handed to the pixel shader is clean.
        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);
        list.pending_barriers.lazy.as_ref().unwrap().clear_all_dirty();
        mark_dirty(&list, DIRTY_COMPUTE_SHADING);
        title_groups(&list, 1, std::ptr::from_ref(&second).cast());
        flush(&list);
        assert!(globals_recorded(&log).is_empty());
        // A barrier that carries the pixel shader's view to every shader ends it.
        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);
        list.pending_barriers.lazy.as_ref().unwrap().clear_all_dirty();
        mark_dirty(&list, DIRTY_COMPUTE_SHADING);
        title_groups(&list, 1, std::ptr::from_ref(&first).cast());
        flush(&list);
        let everything = [buffer([SYNC_ALL, SYNC_ALL], [ACCESS_COMMON, ACCESS_COMMON])];
        let full = buffers(&everything);
        title_groups(&list, 1, std::ptr::from_ref(&full).cast());
        flush(&list);
        title_groups(&list, 1, std::ptr::from_ref(&second).cast());
        flush(&list);
        assert!(!globals_recorded(&log).iter().any(passes));
    }

    /// The same through a texture: a draw's target goes to the compute
    /// shader's reads, and a global barrier passes those on to the pixel
    /// shader with no dispatch between. The global is from a stage that did
    /// nothing, and is all that orders the draw ahead of the pixel shader.
    #[test]
    fn a_global_behind_a_texture_barrier_passes_the_texture_on() {
        use crate::host::pix_test_support::mock_host_list;
        use crate::resource::copyback_tests::host_texture;
        let texture = host_texture();
        let to = |sync: u32| Texture {
            sync: [SYNC_RENDER_TARGET, sync],
            access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ],
            resource: texture.texture.as_raw(),
            sub: WHOLE,
            flags: 0,
        };
        let on_to_pixel = Global { sync: [SYNC_COMPUTE_SHADING, DIRTY_PIXEL_SHADING], access: [ACCESS_SHADER_RESOURCE; 2] };
        let recorded = |first: Option<Texture>, flush_between: bool| {
            let (mut list, log) = mock_host_list();
            list.pending_barriers = Pending::with_lazy(true);
            let lazy = list.pending_barriers.lazy.as_ref().unwrap();
            lazy.clear_all_dirty();
            mark_dirty(&list, DIRTY_DRAW);
            let queue = |global: Option<Global>, texture: Option<Texture>| {
                let mut batch = lazy.queue.lock().unwrap();
                batch.globals.extend(global);
                batch.textures.extend(texture);
                lazy.non_empty.store(true, std::sync::atomic::Ordering::Relaxed);
            };
            queue(None, first);
            if flush_between {
                flush_lazy(&list);
            }
            queue(Some(on_to_pixel), None);
            flush(&list);
            log.assert_no_failures();
            globals_recorded(&log)
        };
        for flush_between in [false, true] {
            assert_eq!(recorded(Some(to(SYNC_COMPUTE_SHADING)), flush_between), [on_to_pixel], "flushed between: {flush_between}");
            // The texture barrier reached the pixel shader itself, or there was none: the global gives nothing.
            assert!(recorded(Some(to(SYNC_ALL_SHADING)), flush_between).is_empty());
            assert!(recorded(None, flush_between).is_empty());
        }
    }

    /// What a recorded barrier hands on, by class: its stages after it where
    /// it leaves part of the class without the work, and nothing where it
    /// carries the work to the whole class; such a barrier also ends what the
    /// stages it drains were handed.
    #[test]
    fn received_work_is_kept_by_class_until_a_barrier_carries_it_to_the_whole_class() {
        let lazy = LazyQueue::new();
        lazy.clear_all_dirty();
        lazy.mark_dirty_stages(DIRTY_COMPUTE_SHADING);
        let to_pixel = Global { sync: [SYNC_COMPUTE_SHADING, DIRTY_PIXEL_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE] };
        lazy.clear_drained_global(to_pixel);
        assert_eq!(lazy.load_received(), [DIRTY_PIXEL_SHADING; CONSUMER_COUNT]);
        assert_eq!(lazy.load_dirty(), [DIRTY_COMPUTE_SHADING; CONSUMER_COUNT]);
        // From the pixel shader to every shader, every access: the shading class is settled.
        let every_shader = 0x1 | ACCESS_STREAM_OUTPUT | ACCESS_SHADER_RESOURCE | ACCESS_CONSTANT_BUFFER | ACCESS_UNORDERED_ACCESS;
        lazy.clear_drained_global(Global { sync: [DIRTY_PIXEL_SHADING, SYNC_ALL_SHADING], access: [ACCESS_UNORDERED_ACCESS, every_shader] });
        let received = lazy.load_received();
        assert_eq!(received[CONSUMER_SHADING], 0);
        // The other classes: every shader stage holds it now, none of them all.
        let shaders = expand_sync_before(SYNC_ALL_SHADING);
        assert_eq!(received[CONSUMER_COPY], shaders | DIRTY_PIXEL_SHADING);
        assert!(!is_clean_for_consumers(DIRTY_VERTEX_SHADING, SYNC_COPY, [0; CONSUMER_COUNT], received));
        assert!(is_clean_for_consumers(DIRTY_VERTEX_SHADING, SYNC_COMPUTE_SHADING, [0; CONSUMER_COUNT], received));
        lazy.clear_all_dirty();
        assert_eq!(lazy.load_received(), [0; CONSUMER_COUNT]);
        // A barrier from one stage hands that stage nothing: a repeat of it
        // finds the stage as it was. From two stages, each is handed the
        // other's work.
        let mut handed = [0; CONSUMER_COUNT];
        note_received(&mut handed, SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING | SYNC_EXECUTE_INDIRECT, ACCESS_SHADER_RESOURCE);
        assert_eq!(handed, [DIRTY_EXECUTE_INDIRECT; CONSUMER_COUNT]);
        let mut handed = [0; CONSUMER_COUNT];
        let two = SYNC_COMPUTE_SHADING | DIRTY_PIXEL_SHADING;
        note_received(&mut handed, two, two, ACCESS_SHADER_RESOURCE);
        assert_eq!(handed, [two; CONSUMER_COUNT]);
        lazy.note_received(SYNC_COMPUTE_SHADING, SYNC_COPY, ACCESS_COPY_SOURCE);
        assert_eq!(lazy.load_received(), [DIRTY_COPY; CONSUMER_COUNT]);
        lazy.clear();
        assert_eq!(lazy.load_received(), [0; CONSUMER_COUNT]);
    }

    #[test]
    fn lazy_barriers_compose_textures_in_place_and_flush_on_mismatch() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
        use crate::resource::copyback_tests::host_texture;

        let tex_a = host_texture();
        let raw_a = tex_a.texture.as_raw();

        // 1. Compatible A -> B then B -> C composes in place when `prev.sync[0]` covers `next.sync[0]`, preserving DISCARD.
        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);
        let lazy = list.pending_barriers.lazy.as_ref().unwrap();
        let ab = Texture {
            sync: [SYNC_NONE, SYNC_RENDER_TARGET],
            access: [ACCESS_NO_ACCESS, ACCESS_RENDER_TARGET],
            layout: [LAYOUT_UNDEFINED, LAYOUT_RENDER_TARGET],
            resource: raw_a,
            sub: WHOLE,
            flags: 1,
        };
        let bc = Texture {
            sync: [SYNC_NONE, SYNC_ALL_SHADING],
            access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
            resource: raw_a,
            sub: WHOLE,
            flags: 0,
        };
        let mut r1 = Read { lazy: true, ..Read::default() };
        r1.textures.push(ab);
        enqueue_lazy(&list, lazy, &mut r1);
        let mut r2 = Read { lazy: true, ..Read::default() };
        r2.textures.push(bc);
        enqueue_lazy(&list, lazy, &mut r2);
        // Must not have flushed on compatible composition.
        assert!(log.ops.lock().unwrap().is_empty(), "compatible A->B->C must compose without flushing");
        {
            let batch = lazy.queue.lock().unwrap();
            assert_eq!(batch.textures.len(), 1);
            let composed = batch.textures[0];
            assert_eq!(composed.layout, [LAYOUT_UNDEFINED, LAYOUT_SHADER_RESOURCE]);
            assert_eq!(composed.sync, [SYNC_NONE, SYNC_ALL_SHADING]);
            assert_eq!(composed.access, [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE]);
            assert_eq!(composed.flags, 1, "DISCARD flag must be preserved");
        }
        flush(&list);
        assert_eq!(*log.ops.lock().unwrap(), [MockListPixOp::Barrier(1)]);

        // 2. Incompatible layout mismatch (prev.after != next.before) flushes first -> 2 Barrier calls.
        let (mut list2, log2) = mock_host_list();
        list2.pending_barriers = Pending::with_lazy(true);
        let lazy2 = list2.pending_barriers.lazy.as_ref().unwrap();
        let mut m1 = Read { lazy: true, ..Read::default() };
        m1.textures.push(Texture {
            sync: [SYNC_RENDER_TARGET, SYNC_ALL_SHADING],
            access: [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_SHADER_RESOURCE],
            resource: raw_a,
            sub: WHOLE,
            flags: 0,
        });
        enqueue_lazy(&list2, lazy2, &mut m1);
        let mut m2 = Read { lazy: true, ..Read::default() };
        m2.textures.push(Texture {
            sync: [SYNC_COPY, SYNC_ALL_SHADING],
            access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_COPY_DEST, LAYOUT_SHADER_RESOURCE],
            resource: raw_a,
            sub: WHOLE,
            flags: 0,
        });
        enqueue_lazy(&list2, lazy2, &mut m2);
        flush(&list2);
        assert_eq!(*log2.ops.lock().unwrap(), [MockListPixOp::Barrier(1), MockListPixOp::Barrier(1)]);

        // 3. Incompatible subresource range flushes first -> 2 Barrier calls.
        let (mut list3, log3) = mock_host_list();
        list3.pending_barriers = Pending::with_lazy(true);
        let lazy3 = list3.pending_barriers.lazy.as_ref().unwrap();
        let mut s1 = Read { lazy: true, ..Read::default() };
        s1.textures.push(Texture {
            sync: [SYNC_RENDER_TARGET, SYNC_COPY],
            access: [ACCESS_RENDER_TARGET, ACCESS_COPY_SOURCE],
            layout: [LAYOUT_RENDER_TARGET, LAYOUT_COPY_SOURCE],
            resource: raw_a,
            sub: [0, 1, 0, 1, 0, 1],
            flags: 0,
        });
        enqueue_lazy(&list3, lazy3, &mut s1);
        let mut s2 = Read { lazy: true, ..Read::default() };
        s2.textures.push(Texture {
            sync: [SYNC_COPY, SYNC_ALL_SHADING],
            access: [ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_COPY_SOURCE, LAYOUT_SHADER_RESOURCE],
            resource: raw_a,
            sub: [1, 1, 0, 1, 0, 1],
            flags: 0,
        });
        enqueue_lazy(&list3, lazy3, &mut s2);
        flush(&list3);
        assert_eq!(*log3.ops.lock().unwrap(), [MockListPixOp::Barrier(1), MockListPixOp::Barrier(1)]);
    }

    #[test]
    fn lazy_barriers_split_begin_survives_flush_and_matches_by_resource() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};

        let make_group = |record: &BufferRecord| Group {
            kind: GROUP_BUFFER,
            count: 1,
            records: std::ptr::from_ref(record).cast(),
        };
        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);

        // Two interleaved split begins on distinct resources.
        let begin_a = BufferRecord {
            sync: [SYNC_COMPUTE_SHADING, SYNC_SPLIT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
            resource: 0x1110,
            offset: 0,
            size: u64::MAX,
        };
        let begin_b = BufferRecord {
            sync: [SYNC_COPY, SYNC_SPLIT],
            access: [ACCESS_COPY_DEST, ACCESS_NO_ACCESS],
            resource: 0x2220,
            offset: 0,
            size: u64::MAX,
        };
        let g_ba = make_group(&begin_a);
        let g_bb = make_group(&begin_b);
        title_groups(&list, 1, std::ptr::from_ref(&g_ba).cast());
        title_groups(&list, 1, std::ptr::from_ref(&g_bb).cast());
        // Intervening flush + unrelated draw must NOT wipe saved split begins.
        flush(&list);
        mark_dirty(&list, DIRTY_DRAW);
        assert!(log.ops.lock().unwrap().is_empty());

        // Matching ends arrive out of order: each recovers its own narrow producer scope.
        let end_b = BufferRecord {
            sync: [SYNC_SPLIT, SYNC_ALL_SHADING],
            access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE],
            resource: 0x2220,
            offset: 0,
            size: u64::MAX,
        };
        let end_a = BufferRecord {
            sync: [SYNC_SPLIT, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_NO_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            resource: 0x1110,
            offset: 0,
            size: u64::MAX,
        };
        let g_eb = make_group(&end_b);
        let g_ea = make_group(&end_a);
        title_groups(&list, 1, std::ptr::from_ref(&g_eb).cast());
        flush(&list);
        title_groups(&list, 1, std::ptr::from_ref(&g_ea).cast());
        flush(&list);

        // Unmatched cross-list end falls back safely to SYNC_ALL + ACCESS_COMMON.
        let end_unmatched = BufferRecord {
            sync: [SYNC_SPLIT, SYNC_COPY],
            access: [ACCESS_NO_ACCESS, ACCESS_COPY_SOURCE],
            resource: 0x3330,
            offset: 0,
            size: u64::MAX,
        };
        let g_eu = make_group(&end_unmatched);
        title_groups(&list, 1, std::ptr::from_ref(&g_eu).cast());
        flush(&list);
        log.assert_no_failures();

        let mut expected_ea = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        normalize_indirect_reads(&mut expected_ea, crate::indirect::may_read_arguments());
        assert_eq!(
            *log.ops.lock().unwrap(),
            [
                MockListPixOp::Global(Global {
                    sync: [SYNC_COPY, SYNC_ALL_SHADING],
                    access: [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE],
                }),
                MockListPixOp::Global(expected_ea),
                MockListPixOp::Global(Global {
                    sync: [SYNC_ALL, SYNC_COPY],
                    access: [ACCESS_COMMON, ACCESS_COMMON],
                }),
            ]
        );
    }

    #[test]
    fn lazy_barriers_narrow_fed_buffer_updates_dirty_matrix_and_preserves_after_full() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
        if crate::host::host().is_none() {
            return;
        }
        static FED_A: [u8; 256 * 1024] = [0; 256 * 1024];
        static FED_B: [u8; 256 * 1024] = [0; 256 * 1024];
        let fed_a = crate::shadow::Shadow::test_fed(&FED_A);
        let fed_b = crate::shadow::Shadow::test_fed(&FED_B);

        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);
        let lazy = list.pending_barriers.lazy.as_ref().unwrap();
        lazy.clear_all_dirty();

        // Compute dispatch dirties COMPUTE.
        mark_dirty(&list, DIRTY_COMPUTE_SHADING);

        let scope = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            access: [
                ACCESS_UNORDERED_ACCESS,
                0x1 | ACCESS_STREAM_OUTPUT
                    | ACCESS_SHADER_RESOURCE
                    | ACCESS_CONSTANT_BUFFER
                    | ACCESS_UNORDERED_ACCESS,
            ],
        };

        // 1. Narrowed fed-heap buffer barrier on A flushes and marks A drained for SHADING.
        let mut r1 = Read { lazy: true, ..Read::default() };
        r1.buffers.push(buffer_barrier(&fed_a.buffer, scope));
        enqueue_lazy(&list, lazy, &mut r1);
        flush(&list);
        assert_eq!(*log.ops.lock().unwrap(), [MockListPixOp::BufferBarrier(fed_a.buffer.as_raw() as usize, scope)]);

        // 2. Unrelated draw marks DIRTY_DRAW (not COMPUTE): redundant COMPUTE->SHADING on A is elided!
        mark_dirty(&list, DIRTY_DRAW);
        let mut r2 = Read { lazy: true, ..Read::default() };
        r2.buffers.push(buffer_barrier(&fed_a.buffer, scope));
        enqueue_lazy(&list, lazy, &mut r2);
        flush(&list);
        assert_eq!(log.ops.lock().unwrap().len(), 1, "narrowed fed buffer A must stay elided across unrelated draw");

        // 3. Distinct fed-heap buffer B was NOT drained by A's barrier -> MUST be preserved!
        let mut r3 = Read { lazy: true, ..Read::default() };
        r3.buffers.push(buffer_barrier(&fed_b.buffer, scope));
        enqueue_lazy(&list, lazy, &mut r3);
        flush(&list);
        assert_eq!(log.ops.lock().unwrap().len(), 2, "distinct buffer B must not be elided by buffer A barrier");

        // 4. Buffer barrier alongside [FULL] global does not destroy after_full_barrier.
        let mut r4 = Read { lazy: true, ..Read::default() };
        r4.kept.push(FULL);
        r4.buffers.push(buffer_barrier(&fed_a.buffer, scope));
        enqueue_lazy(&list, lazy, &mut r4);
        let batch = lazy.queue.lock().unwrap();
        let has_non_subsumed = !batch.textures.is_empty()
            || batch.buffers.iter().any(|b| {
                b.AccessBefore.0 as u32 == ACCESS_NO_ACCESS || b.AccessAfter.0 as u32 == ACCESS_NO_ACCESS
            })
            || (!batch.buffers.is_empty() && batch.globals != [FULL]);
        assert!(after_full_state(false, &batch.globals, has_non_subsumed, []));
        drop(batch);
        log.assert_no_failures();
    }

    #[test]
    fn lazy_normalize_indirect_reads_stays_narrow_and_respects_global_takes() {
        const ACCESS_RENDER_TARGET: u32 = 0x8;
        // 1. When !may_read_arguments(), neither COMPUTE_SHADING nor SHADER_RESOURCE is added.
        let mut no_clamp = Read { lazy: true, ..Read::default() };
        no_clamp.kept.push(Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        });
        no_clamp.normalize_globals_with(false);
        assert_eq!(
            no_clamp.kept,
            [Global {
                sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
                access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            }]
        );
        assert!(no_clamp.kept[0].global_takes());

        // 2. Buffer-write -> indirect pairs add COMPUTE_SHADING + SHADER_RESOURCE and stay narrow.
        let mut buf_writes = Read { lazy: true, ..Read::default() };
        for (sync_before, acc_before) in [
            (SYNC_COMPUTE_SHADING, ACCESS_UNORDERED_ACCESS),
            (SYNC_COPY, ACCESS_COPY_DEST),
            (SYNC_ALL_SHADING, ACCESS_STREAM_OUTPUT),
            (SYNC_COMPUTE_SHADING, ACCESS_SHADER_RESOURCE),
        ] {
            buf_writes.kept.push(Global {
                sync: [sync_before, SYNC_EXECUTE_INDIRECT],
                access: [acc_before, ACCESS_INDIRECT_ARGUMENT],
            });
        }
        buf_writes.normalize_globals_with(true);
        for g in &buf_writes.kept {
            assert_eq!(g.sync[1], SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING);
            assert_eq!(g.access[1], ACCESS_INDIRECT_ARGUMENT | ACCESS_SHADER_RESOURCE);
            assert_ne!(g.access, [ACCESS_COMMON; 2]);
            assert!(g.global_takes(), "valid indirect barrier must satisfy global_takes: {g:?}");
        }

        // 3. Texture-only writes (RT / DS / ResolveDest) -> indirect stay narrow under lazy mode
        //    instead of widening to [ACCESS_COMMON; 2], while default (lazy=false) is unchanged.
        for acc_before in [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_RENDER_TARGET, ACCESS_RESOLVE_DEST] {
            let mut lazy_read = Read { lazy: true, ..Read::default() };
            lazy_read.kept.push(Global {
                sync: [SYNC_ALL, SYNC_EXECUTE_INDIRECT],
                access: [acc_before, ACCESS_INDIRECT_ARGUMENT],
            });
            lazy_read.normalize_globals_with(true);
            assert_eq!(
                lazy_read.kept[0],
                Global {
                    sync: [SYNC_ALL, SYNC_EXECUTE_INDIRECT],
                    access: [acc_before, ACCESS_INDIRECT_ARGUMENT],
                }
            );
            assert!(lazy_read.kept[0].global_takes());

            let mut eager_read = Read { lazy: false, ..Read::default() };
            eager_read.kept.push(Global {
                sync: [SYNC_ALL, SYNC_EXECUTE_INDIRECT],
                access: [acc_before, ACCESS_INDIRECT_ARGUMENT],
            });
            eager_read.normalize_globals_with(true);
            assert_eq!(eager_read.kept[0].access, [ACCESS_COMMON; 2]);
        }

        // 4. Truly invalid global pairs (NO_ACCESS, COMMON -> narrow, incompatible layouts)
        //    still widen to [ACCESS_COMMON; 2] under lazy mode.
        let mut invalid = Read { lazy: true, ..Read::default() };
        for access in [
            [ACCESS_NO_ACCESS, ACCESS_INDIRECT_ARGUMENT],
            [ACCESS_COMMON, ACCESS_INDIRECT_ARGUMENT],
            [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_SHADER_RESOURCE],
            [ACCESS_DEPTH_STENCIL_WRITE, ACCESS_COMMON],
        ] {
            invalid.kept.push(Global { sync: [SYNC_ALL, SYNC_EXECUTE_INDIRECT], access });
        }
        invalid.normalize_globals_with(true);
        for g in &invalid.kept {
            assert_eq!(g.access, [ACCESS_COMMON; 2], "invalid pair must still widen: {g:?}");
            assert!(g.global_takes());
        }
    }

    #[test]
    fn compose_texture_rejects_uncovered_sync_before_and_flushes_cleanly() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
        use crate::resource::copyback_tests::host_texture;

        let tex = host_texture();
        let raw = tex.texture.as_raw();

        // Case 1 (Debug Layer id=1331): UAV -> COMMON (SYNC_ALL_SHADING / ACCESS_UNORDERED_ACCESS)
        // followed by COMMON -> SRV (SYNC_COPY / ACCESS_COPY_SOURCE).
        // Must NOT OR SYNC_COPY into SYNC_ALL_SHADING with ACCESS_UNORDERED_ACCESS.
        let prev_uav = Texture {
            sync: [SYNC_ALL_SHADING, SYNC_COPY],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_COPY_SOURCE],
            layout: [LAYOUT_UNORDERED_ACCESS, LAYOUT_COMMON],
            resource: raw,
            sub: WHOLE,
            flags: 0,
        };
        let next_srv = Texture {
            sync: [SYNC_COPY, SYNC_ALL_SHADING],
            access: [ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE],
            resource: raw,
            sub: WHOLE,
            flags: 0,
        };
        assert!(
            compose_texture(&prev_uav, &next_srv).is_none(),
            "uncovered SYNC_COPY must not compose onto ACCESS_UNORDERED_ACCESS"
        );

        let (mut list1, log1) = mock_host_list();
        list1.pending_barriers = Pending::with_lazy(true);
        let lazy1 = list1.pending_barriers.lazy.as_ref().unwrap();
        let mut r1 = Read { lazy: true, ..Read::default() };
        r1.textures.push(prev_uav);
        enqueue_lazy(&list1, lazy1, &mut r1);
        let mut r2 = Read { lazy: true, ..Read::default() };
        r2.textures.push(next_srv);
        enqueue_lazy(&list1, lazy1, &mut r2);
        // Enqueuing `next_srv` must have flushed `prev_uav` first.
        assert_eq!(*log1.ops.lock().unwrap(), [MockListPixOp::Barrier(1)]);
        flush(&list1);
        assert_eq!(*log1.ops.lock().unwrap(), [MockListPixOp::Barrier(1), MockListPixOp::Barrier(1)]);

        // Case 2: UNDEFINED -> UAV (SYNC_NONE / ACCESS_NO_ACCESS) followed by
        // UAV -> SRV (SYNC_COPY / ACCESS_COPY_SOURCE). Must NOT replace SYNC_NONE with SYNC_COPY.
        let prev_undef = Texture {
            sync: [SYNC_NONE, SYNC_ALL_SHADING],
            access: [ACCESS_NO_ACCESS, ACCESS_UNORDERED_ACCESS],
            layout: [LAYOUT_UNDEFINED, LAYOUT_UNORDERED_ACCESS],
            resource: raw,
            sub: WHOLE,
            flags: 1,
        };
        let next_copy = Texture {
            sync: [SYNC_COPY, SYNC_ALL_SHADING],
            access: [ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE],
            resource: raw,
            sub: WHOLE,
            flags: 0,
        };
        assert!(
            compose_texture(&prev_undef, &next_copy).is_none(),
            "SYNC_NONE must not be replaced by non-NONE next.sync[0]"
        );

        let (mut list2, log2) = mock_host_list();
        list2.pending_barriers = Pending::with_lazy(true);
        let lazy2 = list2.pending_barriers.lazy.as_ref().unwrap();
        let mut u1 = Read { lazy: true, ..Read::default() };
        u1.textures.push(prev_undef);
        enqueue_lazy(&list2, lazy2, &mut u1);
        let mut u2 = Read { lazy: true, ..Read::default() };
        u2.textures.push(next_copy);
        enqueue_lazy(&list2, lazy2, &mut u2);
        assert_eq!(*log2.ops.lock().unwrap(), [MockListPixOp::Barrier(1)]);
        flush(&list2);
        assert_eq!(*log2.ops.lock().unwrap(), [MockListPixOp::Barrier(1), MockListPixOp::Barrier(1)]);

        // Case 3: Covered `prev.sync[0] == SYNC_ALL` still composes cleanly without synthesizing new sync bits.
        let prev_all = Texture {
            sync: [SYNC_ALL, SYNC_COPY],
            access: [ACCESS_COMMON, ACCESS_COPY_SOURCE],
            layout: [LAYOUT_COMMON, LAYOUT_COPY_SOURCE],
            resource: raw,
            sub: WHOLE,
            flags: 0,
        };
        let next_from_copy = Texture {
            sync: [SYNC_COPY, SYNC_ALL_SHADING],
            access: [ACCESS_COPY_SOURCE, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_COPY_SOURCE, LAYOUT_SHADER_RESOURCE],
            resource: raw,
            sub: WHOLE,
            flags: 0,
        };
        let composed = compose_texture(&prev_all, &next_from_copy).expect("SYNC_ALL covers SYNC_COPY");
        assert_eq!(composed.sync, [SYNC_ALL, SYNC_ALL_SHADING]);
        assert_eq!(composed.access, [ACCESS_COMMON, ACCESS_SHADER_RESOURCE]);
        assert_eq!(composed.layout, [LAYOUT_COMMON, LAYOUT_SHADER_RESOURCE]);

        // Case 4: `buffer_access` rejects extra incompatible sync bits (id=1331) and split-end widens invalid pairs to FULL.
        assert!(!buffer_access(Global {
            sync: [SYNC_ALL_SHADING | SYNC_COPY, SYNC_ALL_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        }));
        assert!(!buffer_access(Global {
            sync: [SYNC_ALL, SYNC_EXECUTE_INDIRECT | SYNC_COMPUTE_SHADING],
            access: [ACCESS_COMMON, ACCESS_INDIRECT_ARGUMENT],
        }));
        let mut split_read = Read { lazy: true, ..Read::default() };
        split_read.take_for(
            0x4440,
            Global { sync: [SYNC_COPY, SYNC_SPLIT], access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS] },
            None,
        );
        split_read.take_for(
            0x4440,
            Global { sync: [SYNC_SPLIT, SYNC_ALL_SHADING], access: [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE] },
            None,
        );
        assert_eq!(split_read.kept, [FULL], "invalid split-end (SYNC_COPY + ACCESS_UNORDERED_ACCESS) must widen to FULL");
    }

    #[test]
    fn lazy_buffer_rar_requires_after_full_and_keeps_writes_common_split_and_indirect() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
        let reads = [
            buffer([SYNC_COMPUTE_SHADING, DIRTY_VERTEX_SHADING], [ACCESS_SHADER_RESOURCE, ACCESS_CONSTANT_BUFFER]),
            buffer([DIRTY_VERTEX_SHADING, SYNC_COPY], [0x1, ACCESS_COPY_SOURCE]),
            buffer([SYNC_INDEX_INPUT, DIRTY_PIXEL_SHADING], [0x4, ACCESS_SHADER_RESOURCE]),
        ];
        let group = buffers(&reads);

        // Default (lazy = false, after_full = false): pure read->read is NOT elided.
        let mut off = Read { lazy: false, ..Read::default() };
        read_with_lazy(1, std::ptr::from_ref(&group).cast(), &mut off, false, None);
        assert_eq!(off.kept.len(), 3);
        #[cfg(feature = "diagnostics")]
        assert_eq!(off.rar, 0);

        // Lazy (lazy = true, after_full = false): pure read->read is preserved to avoid breaking chained write visibility.
        let mut uncovered = Read { lazy: true, ..Read::default() };
        read_with_lazy(1, std::ptr::from_ref(&group).cast(), &mut uncovered, false, None);
        assert_eq!(uncovered.kept.len(), 3, "uncovered RAR must be preserved");
        #[cfg(feature = "diagnostics")]
        assert_eq!(uncovered.rar, 0);

        // Lazy (lazy = true, after_full = true): all pure read->read entries ARE elided.
        let mut on = Read { lazy: true, ..Read::default() };
        read_with_lazy(1, std::ptr::from_ref(&group).cast(), &mut on, true, None);
        assert!(on.kept.is_empty(), "expected RAR elision when covered, kept {:?}", on.kept);
        #[cfg(feature = "diagnostics")]
        assert_eq!(on.rar, 3);

        // End-to-end on a lazy HostList with after_full = true: nothing enqueued or emitted.
        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);
        list.after_full_barrier.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(!title_groups(&list, 1, std::ptr::from_ref(&group).cast()));
        assert!(!list.pending_barriers.lazy_non_empty());
        flush(&list);
        assert!(log.ops.lock().unwrap().is_empty());

        // Non-RAR cases must NOT be elided even when lazy = true:
        // write->read, ACCESS_COMMON, ACCESS_NO_ACCESS, SYNC_SPLIT, and indirect-ordering.
        let must_keep = [
            buffer([SYNC_COMPUTE_SHADING, DIRTY_PIXEL_SHADING], [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE]),
            buffer([SYNC_COPY, SYNC_COMPUTE_SHADING], [ACCESS_COPY_DEST, ACCESS_SHADER_RESOURCE]),
            buffer([SYNC_ALL, SYNC_ALL_SHADING], [ACCESS_COMMON, ACCESS_SHADER_RESOURCE]),
            buffer([SYNC_ALL_SHADING, SYNC_ALL], [ACCESS_SHADER_RESOURCE, ACCESS_COMMON]),
            buffer([SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING], [ACCESS_SHADER_RESOURCE, ACCESS_NO_ACCESS]),
            buffer([SYNC_COPY, SYNC_EXECUTE_INDIRECT], [ACCESS_COPY_SOURCE, ACCESS_INDIRECT_ARGUMENT]),
        ];
        for entry in must_keep {
            let entries = [entry];
            let g = buffers(&entries);
            let mut r = Read { lazy: true, ..Read::default() };
            read_with_lazy(1, std::ptr::from_ref(&g).cast(), &mut r, false, None);
            assert_eq!(r.kept.len(), 1, "entry {:?} must not be RAR-elided", entry.access);
            #[cfg(feature = "diagnostics")]
            assert_eq!(r.rar, 0);
        }

        // SYNC_SPLIT begin/end with read accesses must NOT be elided as RAR (begin is saved, end emits).
        let split_entries = [
            BufferRecord { resource: 0x5550, ..buffer([SYNC_COMPUTE_SHADING, SYNC_SPLIT], [ACCESS_SHADER_RESOURCE, ACCESS_NO_ACCESS]) },
            BufferRecord { resource: 0x5550, ..buffer([SYNC_SPLIT, DIRTY_PIXEL_SHADING], [ACCESS_NO_ACCESS, ACCESS_SHADER_RESOURCE]) },
        ];
        let split_group = buffers(&split_entries);
        let mut sr = Read { lazy: true, ..Read::default() };
        read_with_lazy(1, std::ptr::from_ref(&split_group).cast(), &mut sr, false, None);
        assert_eq!(sr.kept.len(), 1, "split pair must not be RAR-elided");
        #[cfg(feature = "diagnostics")]
        assert_eq!(sr.rar, 0);

        let _ = MockListPixOp::Close;
    }

    #[test]
    fn lazy_same_layout_rar_texture_elision_and_exclusions() {
        use crate::host::pix_test_support::mock_resource;
        let res = mock_resource();
        let raw = res.as_raw();
        let mk = |sync, access, layout, flags| Texture { sync, access, layout, resource: raw, sub: WHOLE, flags };

        let rar_tex = mk(
            [DIRTY_PIXEL_SHADING, SYNC_COMPUTE_SHADING],
            [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE | ACCESS_COPY_SOURCE],
            [LAYOUT_GENERIC_READ, LAYOUT_GENERIC_READ],
            0,
        );
        let layout_change = mk(
            [SYNC_RENDER_TARGET, DIRTY_PIXEL_SHADING],
            [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            [LAYOUT_RENDER_TARGET, LAYOUT_GENERIC_READ],
            0,
        );
        let undef_tex = mk(
            [SYNC_ALL, SYNC_ALL],
            [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            [LAYOUT_UNDEFINED, LAYOUT_UNDEFINED],
            0,
        );
        let flagged_tex = mk(
            [DIRTY_PIXEL_SHADING, SYNC_COMPUTE_SHADING],
            [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            [LAYOUT_GENERIC_READ, LAYOUT_GENERIC_READ],
            1,
        );
        let uav_tex = mk(
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            [LAYOUT_COMMON, LAYOUT_COMMON],
            0,
        );
        let rt_tex = mk(
            [SYNC_RENDER_TARGET, SYNC_RENDER_TARGET],
            [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
            [LAYOUT_COMMON, LAYOUT_COMMON],
            0,
        );
        let common_tex = mk(
            [SYNC_ALL, SYNC_COMPUTE_SHADING],
            [ACCESS_COMMON, ACCESS_SHADER_RESOURCE],
            [LAYOUT_GENERIC_READ, LAYOUT_GENERIC_READ],
            0,
        );
        let sync_none_tex = mk(
            [SYNC_NONE, SYNC_COMPUTE_SHADING],
            [ACCESS_SHADER_RESOURCE, ACCESS_SHADER_RESOURCE],
            [LAYOUT_GENERIC_READ, LAYOUT_GENERIC_READ],
            0,
        );
        let repaired_tex = rar_tex;
        let twin_ineligible_tex = rar_tex;

        let mut r = Read { lazy: true, ..Read::default() };
        r.textures = vec![
            rar_tex,           // 0 -> elided
            layout_change,     // 1 -> kept (new idx 0)
            undef_tex,         // 2 -> kept (new idx 1)
            flagged_tex,       // 3 -> kept (new idx 2)
            uav_tex,           // 4 -> kept (new idx 3)
            rt_tex,            // 5 -> kept (new idx 4)
            common_tex,        // 6 -> kept (new idx 5)
            sync_none_tex,     // 7 -> kept (new idx 6)
            repaired_tex,      // 8 -> kept because of repair (new idx 7)
            twin_ineligible_tex, // 9 -> kept because tex_rar_eligible[9] == false (new idx 8)
        ];
        r.tex_rar_eligible = vec![true, true, true, true, true, true, true, true, true, false];
        r.repairs.push((8, layout_change));
        r.zeroed.push(2);
        r.copied.push(4);

        // When not covered (after_full == false), nothing is elided even when lazy = true.
        let mut uncovered = Read { lazy: true, ..Read::default() };
        uncovered.textures.push(rar_tex);
        uncovered.tex_rar_eligible.push(true);
        elide_rar_textures(&mut uncovered, false);
        assert_eq!(uncovered.textures.len(), 1);

        elide_rar_textures(&mut r, true);
        assert_eq!(r.textures.len(), 9, "only index 0 (pure same-layout RAR) should be elided");
        assert_eq!(r.repairs[0].0, 7, "repair index must be remapped after elision");
        assert_eq!(r.zeroed, [1], "zeroed index must be remapped after elision");
        assert_eq!(r.copied, [3], "copied index must be remapped after elision");
        #[cfg(feature = "diagnostics")]
        assert_eq!(r.rar, 1);

        // With lazy = false, nothing is elided.
        let mut off = Read { lazy: false, ..Read::default() };
        off.textures.push(rar_tex);
        off.tex_rar_eligible.push(true);
        elide_rar_textures(&mut off, true);
        assert_eq!(off.textures.len(), 1);
    }

    #[test]
    fn flush_lazy_for_defers_disjoint_stages_and_flushes_matching_or_conservative() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list, mock_resource};

        // 1. Compute-only barrier stays queued across graphics draw, then flushes on compute dispatch.
        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);
        let compute_only = [buffer(
            [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        )];
        let group = buffers(&compute_only);
        title_groups(&list, 1, std::ptr::from_ref(&group).cast());
        assert!(list.pending_barriers.lazy_non_empty());

        flush_lazy_for(&list, CONSUMER_GRAPHICS_SYNC);
        assert!(list.pending_barriers.lazy_non_empty(), "compute-only barrier must stay queued across graphics draw");
        assert!(log.ops.lock().unwrap().is_empty());

        flush_lazy_for(&list, CONSUMER_COMPUTE_SYNC);
        assert!(!list.pending_barriers.lazy_non_empty(), "compute-only barrier must flush on compute dispatch");
        assert_eq!(log.ops.lock().unwrap().len(), 1);

        // 2. Graphics-only barrier stays queued across compute dispatch, then flushes on graphics draw.
        let (mut list2, log2) = mock_host_list();
        list2.pending_barriers = Pending::with_lazy(true);
        let gfx_only = [buffer(
            [SYNC_RENDER_TARGET, DIRTY_PIXEL_SHADING],
            [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
        )];
        let group2 = buffers(&gfx_only);
        title_groups(&list2, 1, std::ptr::from_ref(&group2).cast());
        assert!(list2.pending_barriers.lazy_non_empty());

        flush_lazy_for(&list2, CONSUMER_COMPUTE_SYNC);
        assert!(list2.pending_barriers.lazy_non_empty(), "graphics-only barrier must stay queued across compute dispatch");
        assert!(log2.ops.lock().unwrap().is_empty());

        flush_lazy_for(&list2, CONSUMER_GRAPHICS_SYNC);
        assert!(!list2.pending_barriers.lazy_non_empty(), "graphics-only barrier must flush on graphics draw");
        assert_eq!(log2.ops.lock().unwrap().len(), 1);

        // 3. Conservative flushes: SYNC_ALL, layout-changing texture, and ACCESS_NO_ACCESS buffer.
        let (mut list3, log3) = mock_host_list();
        list3.pending_barriers = Pending::with_lazy(true);
        let all_g = [buffer([SYNC_COMPUTE_SHADING, SYNC_ALL], [ACCESS_UNORDERED_ACCESS, ACCESS_COMMON])];
        let g3 = buffers(&all_g);
        title_groups(&list3, 1, std::ptr::from_ref(&g3).cast());
        flush_lazy_for(&list3, CONSUMER_GRAPHICS_SYNC);
        assert!(!list3.pending_barriers.lazy_non_empty(), "SYNC_ALL must always flush");
        assert_eq!(log3.ops.lock().unwrap().len(), 1);

        let res = mock_resource();
        let (mut list4, log4) = mock_host_list();
        list4.pending_barriers = Pending::with_lazy(true);
        let lazy4 = list4.pending_barriers.lazy.as_ref().unwrap();
        let mut tr = Read { lazy: true, ..Read::default() };
        tr.textures.push(Texture {
            sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            layout: [LAYOUT_UNORDERED_ACCESS, LAYOUT_SHADER_RESOURCE],
            resource: res.as_raw(),
            sub: WHOLE,
            flags: 0,
        });
        enqueue_lazy(&list4, lazy4, &mut tr);
        flush_lazy_for(&list4, CONSUMER_GRAPHICS_SYNC);
        assert!(!list4.pending_barriers.lazy_non_empty(), "layout-changing texture must always flush");
        assert_eq!(*log4.ops.lock().unwrap(), [MockListPixOp::Barrier(1)]);

        let (mut list5, log5) = mock_host_list();
        list5.pending_barriers = Pending::with_lazy(true);
        let lazy5 = list5.pending_barriers.lazy.as_ref().unwrap();
        let mut br = Read { lazy: true, ..Read::default() };
        br.buffers.push(buffer_barrier(
            &res,
            Global { sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING], access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS] },
        ));
        enqueue_lazy(&list5, lazy5, &mut br);
        flush_lazy_for(&list5, CONSUMER_GRAPHICS_SYNC);
        assert!(!list5.pending_barriers.lazy_non_empty(), "ACCESS_NO_ACCESS buffer must always flush");
        assert_eq!(
            *log5.ops.lock().unwrap(),
            [MockListPixOp::BufferBarrier(
                res.as_raw() as usize,
                Global {
                    sync: [SYNC_COMPUTE_SHADING, SYNC_COMPUTE_SHADING],
                    access: [ACCESS_UNORDERED_ACCESS, ACCESS_NO_ACCESS],
                },
            )]
        );
    }

    #[test]
    fn clamp_after_targets_indirect_scratch_without_flushing_lazy_queue() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list, mock_resource};
        let scratch = mock_resource();
        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);

        // Queue an unrelated graphics barrier in LazyQueue.
        let gfx = [buffer(
            [SYNC_RENDER_TARGET, DIRTY_PIXEL_SHADING],
            [ACCESS_RENDER_TARGET, ACCESS_SHADER_RESOURCE],
        )];
        let group = buffers(&gfx);
        title_groups(&list, 1, std::ptr::from_ref(&group).cast());
        assert!(list.pending_barriers.lazy_non_empty());

        clamp_after_lazy(&list, &scratch, true);

        // Unrelated LazyQueue entry must remain queued.
        assert!(list.pending_barriers.lazy_non_empty(), "clamp_after must not flush unrelated LazyQueue state");
        assert!(list.kept_for_test(&scratch), "clamp_after must keep indirect_scratch alive");
        let ops = log.ops.lock().unwrap().clone();
        let expected_clamp = Global {
            sync: [SYNC_COMPUTE_SHADING, SYNC_EXECUTE_INDIRECT],
            access: [ACCESS_UNORDERED_ACCESS, ACCESS_INDIRECT_ARGUMENT],
        };
        assert_eq!(ops, [MockListPixOp::BufferBarrier(scratch.as_raw() as usize, expected_clamp)]);
        let bufs = log.buffer_barriers.lock().unwrap().clone();
        assert_eq!(bufs, [(scratch.as_raw() as usize, expected_clamp)]);
        log.assert_no_failures();
    }

    #[test]
    fn window_visibility_enqueues_lazy_and_coalesces_with_subsequent_title_barrier() {
        use crate::host::pix_test_support::{MockListPixOp, mock_host_list};
        let (mut list, log) = mock_host_list();
        list.pending_barriers = Pending::with_lazy(true);
        mark_dirty(&list, DIRTY_COMPUTE_SHADING);

        #[cfg(feature = "diagnostics")]
        let site_before = stats::count(stats::SITE_WINDOW_VISIBILITY);

        wait(&list, Wait::WindowVisibility);
        assert!(list.pending_barriers.lazy_non_empty(), "WindowVisibility must enqueue into LazyQueue");
        assert!(log.ops.lock().unwrap().is_empty(), "WindowVisibility must not flush immediately under lazy");
        #[cfg(feature = "diagnostics")]
        assert_eq!(stats::count(stats::SITE_WINDOW_VISIBILITY), site_before + 1);

        // Immediately following title compute->shading barrier should coalesce with WindowVisibility.
        let title = [buffer(
            [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
            [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
        )];
        let group = buffers(&title);
        title_groups(&list, 1, std::ptr::from_ref(&group).cast());
        assert!(log.ops.lock().unwrap().is_empty(), "coalesced barrier must stay queued until flush");

        flush(&list);
        assert!(!list.pending_barriers.lazy_non_empty());
        assert_eq!(
            *log.ops.lock().unwrap(),
            [MockListPixOp::Global(Wait::WindowVisibility.global())],
            "WindowVisibility and subsumed title barrier must coalesce into one Barrier() call"
        );
        log.assert_no_failures();
    }

    /// A barrier that waits in the queue ends the list's repeated reads when
    /// it is asked for, as one that is recorded at once does.
    #[test]
    fn a_queued_barrier_ends_repeated_reads_at_once() {
        use crate::host::pix_test_support::{mock_host_list, mock_uav_buffer_resource};
        let title_buffer = |list: &HostList| {
            let title = [buffer(
                [SYNC_COMPUTE_SHADING, SYNC_ALL_SHADING],
                [ACCESS_UNORDERED_ACCESS, ACCESS_SHADER_RESOURCE],
            )];
            let group = buffers(&title);
            title_groups(list, 1, std::ptr::from_ref(&group).cast());
        };
        let uav = mock_uav_buffer_resource();
        let window = |list: &HostList| wait(list, Wait::WindowVisibility);
        let window_buffer = |list: &HostList| record_buffer_wait(list, Wait::WindowVisibility, &[&uav]);
        let asks: [(&str, &dyn Fn(&HostList)); 3] = [
            ("a buffer barrier of the title", &title_buffer),
            ("a wait of the layer", &window),
            ("a wait of the layer for one buffer", &window_buffer),
        ];
        for (what, ask) in asks {
            for lazy in [false, true] {
                let (mut list, log) = mock_host_list();
                list.pending_barriers = Pending::with_lazy(lazy);
                mark_dirty(&list, DIRTY_COMPUTE_SHADING);
                let key = list.read_key();
                ask(&list);
                assert_eq!(list.pending_barriers.lazy_non_empty(), lazy, "{what}: queued only with the switch on");
                assert_ne!(list.read_key(), key, "{what}, lazy {lazy}: the next bind must read again");
                flush(&list);
                assert!(!list.pending_barriers.lazy_non_empty());
                log.assert_no_failures();
            }
        }
    }
}
