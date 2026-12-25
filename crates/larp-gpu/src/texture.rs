//! Host copies of the title's textures beside the statements that fill
//! them (`crate::texevents`, `crate::mips`): what the host GPU writes into
//! them by a copy or resolve ([`host_written`]), the copy that brings a
//! view the title placed in another format up to date with the texture the
//! host writes in its memory ([`alias`]), and the detiling the statements
//! use ([`detile_into`]).
//!
//! A texture the title fills gets its bytes only at a statement of the
//! title's or a copy on the card; until the first, its host copy holds
//! zeros. Nothing reads title memory at a use. Diagnostics count a use of
//! such a texture that neither has reached ([`used`]).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::host::{HostList, host};
use crate::object::This;

macro_rules! once {
    ($($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!($($arg)*));
    }};
}

/// One part of a [`Through`]: its layout in the written texture's format,
/// then in the read one's.
type AliasPart = (
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
);

/// The buffer a texture the host writes is copied through into the texture
/// of a view the title placed in its memory in another format
/// ([`alias`]): every level of every layer as each of the two formats lays
/// it out for a copy (the same bytes: the texels are as wide), the written
/// texture's layout first.
struct Through {
    buffer: ID3D12Resource,
    written: D3D12_RESOURCE_DESC,
    read: D3D12_RESOURCE_DESC,
    parts: Vec<AliasPart>,
}

impl Through {
    fn fits(&self, written: &D3D12_RESOURCE_DESC, read: &D3D12_RESOURCE_DESC) -> bool {
        through_fits(&self.written, &self.read, written, read)
    }
}

/// Levels times layers of a texture of `d` (a volume's slices are one part).
fn alias_parts(d: &D3D12_RESOURCE_DESC) -> u32 {
    let layers = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D {
        1
    } else {
        u32::from(d.DepthOrArraySize)
    };
    u32::from(d.MipLevels) * layers
}

/// Whether the cached [`Through`] descriptions still match the current
/// source (`written`) and view (`read`) textures.
fn through_fits(
    cached_written: &D3D12_RESOURCE_DESC,
    cached_read: &D3D12_RESOURCE_DESC,
    written: &D3D12_RESOURCE_DESC,
    read: &D3D12_RESOURCE_DESC,
) -> bool {
    cached_written == written && cached_read == read
}

/// Since the start: alias layouts rebuilt because the textures they were made
/// for changed ([`through_fits`]).
static THROUGH_STALE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The most levels times layers [`alias`] copies (a cube of nine levels).
const ALIAS_PARTS: u32 = 54;

// SAFETY: a device-local buffer only lists record copies with.
unsafe impl Send for Through {}
// SAFETY: as above.
unsafe impl Sync for Through {}

/// The copy buffers of [`alias`], by the placed view's texture.
// Cache hits are read-heavy and may be concurrent across per-thread HostLists.
static THROUGH: RwLock<Option<HashMap<usize, Arc<Through>>>> = RwLock::new(None);

// forget() increments this while holding THROUGH's write lock. alias()
// samples it before lookup and again under the write lock before insertion.
// Any release in between can invalidate the key, so even an unrelated
// release conservatively skips caching a newly made buffer.
static THROUGH_GENERATION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn cache_created<T>(
    map: &mut HashMap<usize, Arc<T>>,
    key: usize,
    created: Arc<T>,
    seen_generation: u64,
    current_generation: u64,
    fits: impl FnOnce(&T) -> bool,
) -> (Arc<T>, Option<Arc<T>>) {
    if let Some(other) = map.get(&key).filter(|t| fits(t)) {
        (other.clone(), None)
    } else if seen_generation != current_generation {
        // Don't repopulate a forgotten key. list.keep pins the buffer if used.
        (created, map.remove(&key))
    } else {
        (created.clone(), map.insert(key, created))
    }
}

/// Read-shared cache lookup. Recheck stale entries under the write lock before
/// removing them: another recorder may have replaced the entry meanwhile.
fn cache_lookup<T>(
    cache: &RwLock<Option<HashMap<usize, Arc<T>>>>,
    key: usize,
    fits: impl Fn(&T) -> bool + Copy,
) -> (Option<Arc<T>>, Option<Arc<T>>) {
    let stale = {
        let map = cache.read().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "diagnostics")]
        let _read_zone = larp_tracy::zone_fine!("alias cache: shared read held");
        let Some(map) = map.as_ref() else {
            return (None, None);
        };
        match map.get(&key) {
            Some(through) if fits(through) => {
                #[cfg(feature = "diagnostics")]
                let _hit_zone = larp_tracy::zone_fine!("alias cache: shared read hit");
                return (Some(through.clone()), None);
            }
            Some(_) => true,
            None => false,
        }
    };
    if !stale {
        return (None, None);
    }

    let mut map = cache.write().unwrap_or_else(|e| e.into_inner());
    #[cfg(feature = "diagnostics")]
    let _write_zone = larp_tracy::zone_fine!("alias cache: stale recheck held");
    let Some(map) = map.as_mut() else {
        return (None, None);
    };
    match map.get(&key) {
        Some(through) if fits(through) => (Some(through.clone()), None),
        Some(_) => (None, map.remove(&key)),
        None => (None, None),
    }
}

/// Brings `placed`, the texture of a view the title placed in the memory
/// of `source` in another format (`crate::resource::alias_of`), up to date
/// with what the host wrote to `source`: the texels of every level and
/// layer are copied as they are, through a buffer (the host copies between
/// two formats of one texel width in no other way). Recorded the first time
/// the list reads the view and again whenever the list used `source` in
/// another way since (wrote it). False if the copy cannot be made: the view
/// shows what `placed`'s own host copy holds.
pub(crate) fn alias(list: &HostList, placed: This, source: This) -> bool {
    const COPY_DEST: u32 = 0x400;
    const COPY_SOURCE: u32 = 0x800;
    let seen_generation = THROUGH_GENERATION.load(std::sync::atomic::Ordering::Acquire);
    let (Some(to), Some(from)) = (
        crate::resource::host_resource(placed),
        crate::resource::host_resource(source),
    ) else {
        return false;
    };
    let Some(host) = host() else { return false };
    // SAFETY: live textures.
    let (of_from, of_to) = unsafe { (from.GetDesc(), to.GetDesc()) };
    let through = {
        let key = placed as usize;
        let (cached, stale) = cache_lookup(&THROUGH, key, |through| through.fits(&of_from, &of_to));
        #[cfg(feature = "diagnostics")]
        crate::formatviews::add(
            if cached.is_some() {
                crate::formatviews::N::AliasCacheHits
            } else {
                crate::formatviews::N::AliasCacheMisses
            },
            1,
        );
        if let Some(stale) = stale {
            let n = THROUGH_STALE.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            if n <= 8 || n.is_power_of_two() {
                tracing::debug!(
                    times = n,
                    view = ?placed,
                    texture = ?source,
                    parts = stale.parts.len(),
                    made_for = ?(stale.written.Format.0, stale.read.Format.0),
                    formats_now = ?(of_from.Format.0, of_to.Format.0),
                    parts_now = ?(alias_parts(&of_from), alias_parts(&of_to)),
                    "alias copies: cached layouts no longer match source/view textures; rebuilding"
                );
            }
            crate::host::retire(stale);
        }
        match cached {
            Some(through) => through,
            None => {
                let parts = alias_parts(&of_from);
                if parts == 0 || parts > ALIAS_PARTS || parts != alias_parts(&of_to) {
                    return false;
                }
                let mut rows = [(); 2]
                    .map(|()| vec![D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(); parts as usize]);
                let mut bytes = [0u64; 2];
                // SAFETY: plain queries; the out pointers are ours and
                // hold `parts` layouts each.
                unsafe {
                    host.device.GetCopyableFootprints(
                        &of_from,
                        0,
                        parts,
                        0,
                        Some(rows[0].as_mut_ptr()),
                        None,
                        None,
                        Some(&mut bytes[0]),
                    );
                    host.device.GetCopyableFootprints(
                        &of_to,
                        0,
                        parts,
                        0,
                        Some(rows[1].as_mut_ptr()),
                        None,
                        None,
                        Some(&mut bytes[1]),
                    );
                }
                let alike = rows[0].iter().zip(&rows[1]).all(|(a, b)| {
                    let (fa, fb) = (a.Footprint, b.Footprint);
                    a.Offset == b.Offset
                        && (fa.Width, fa.Height, fa.Depth, fa.RowPitch)
                            == (fb.Width, fb.Height, fb.Depth, fb.RowPitch)
                });
                if bytes[0] == 0 || bytes[0] != bytes[1] || !alike {
                    return false;
                }
                let Some(buffer) = host.uav_buffer(crate::hostmem::Pool::Textures, bytes[0]) else {
                    return false;
                };
                crate::host::name(&buffer, || {
                    format!(
                        "alias copy {}x{} f{} to f{}",
                        of_from.Width, of_from.Height, of_from.Format.0, of_to.Format.0
                    )
                });
                tracing::debug!(
                    view = ?placed,
                    texture = ?source,
                    width = of_from.Width,
                    height = of_from.Height,
                    parts,
                    written_as = of_from.Format.0,
                    read_as = of_to.Format.0,
                    "alias copies: a view placed in the memory of a texture the host writes, in another format, is read from that texture by a copy on the host"
                );
                let [of_written, of_read] = rows;
                let through = Arc::new(Through {
                    buffer,
                    written: of_from,
                    read: of_to,
                    parts: of_written.into_iter().zip(of_read).collect(),
                });
                // Keep our own Arc until after unlocking so a concurrent
                // winner cannot cause a final COM release under THROUGH.
                let (selected, displaced) = {
                    let mut map = THROUGH.write().unwrap_or_else(|e| e.into_inner());
                    let map = map.get_or_insert_with(HashMap::new);
                    cache_created(
                        map,
                        key,
                        through.clone(),
                        seen_generation,
                        THROUGH_GENERATION.load(std::sync::atomic::Ordering::Acquire),
                        |t| t.fits(&of_from, &of_to),
                    )
                };
                if let Some(old) = displaced {
                    crate::host::retire(old);
                }
                selected
            }
        }
    };
    let first = list.first_use(placed as usize);
    // Refresh on first use and whenever the source's write generation changes.
    // A source SRV read between a write and this alias copy must not hide it.
    // The copy stands where the title reads the view: the source in
    // a layout shaders read it in, which holds a copy's read
    // (`crate::barriers`); the view's own texture is one the title does
    // not track, in the common layout, which holds the copy's write.
    let Some(to_copy) = crate::resource::host_copy(placed) else {
        return false;
    };
    let Some((from_copy, _)) = crate::resource::host_side(source) else {
        return false;
    };
    let written = list.uses(source, &from_copy, COPY_SOURCE);
    let (alias_dirty, write_epoch) = list.alias_write_epoch(&to_copy, &from_copy);
    if !first && !written && !alias_dirty {
        return true;
    }
    crate::list::uses(list, placed, COPY_DEST);
    crate::formatviews::add(crate::formatviews::N::Copies, 1);
    #[cfg(feature = "diagnostics")]
    list.note_op(|| format!("alias copy of {source:?} into {placed:?}"));
    let buffer = &through.buffer;
    // The timing run's slowest programs: what this copy moves.
    #[cfg(feature = "diagnostics")]
    if crate::host::timing_run()
        && let Some(key) = crate::copystat::where_wanted("alias copy")
    {
        let side = |t: &ID3D12Resource| {
            // SAFETY: a live resource.
            let d = unsafe { t.GetDesc() };
            format!(
                "{}x{}x{} mips {} f{} {}",
                d.Width,
                d.Height,
                d.DepthOrArraySize,
                d.MipLevels,
                d.Format.0,
                crate::host::heap_kind(t)
            )
        };
        // SAFETY: a live buffer.
        let bytes = unsafe { buffer.GetDesc() }.Width;
        crate::copystat::where_note(
            key,
            format!(
                "from {source:?} ({}) through a buffer of {bytes:#x} bytes ({}) into {placed:?} ({}): two texture copies \
                 of {} parts, {}",
                side(from),
                crate::host::heap_kind(buffer),
                side(to),
                through.parts.len(),
                if first { "the list's first read of the view" } else { "the source was used another way since the last copy" }
            ),
        );
    }
    record_alias_copy(list, &through, from, to);
    list.alias_refreshed(&to_copy, &from_copy, write_epoch);
    list.keep(buffer);
    true
}

fn record_alias_copy(list: &HostList, through: &Through, from: &ID3D12Resource, to: &ID3D12Resource) {
    let buffer = &through.buffer;
    let part = |texture: &ID3D12Resource, index: usize| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: index as u32,
        },
    };
    let rows = |row: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: *row,
        },
    };
    let (common, read, written) = (
        D3D12_RESOURCE_STATE_COMMON,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    // Raw list calls bypass the deferred RT barrier drain.
    crate::barriers::flush(list);
    // SAFETY: an open list and live resources; the buffer is as big as
    // the footprints and rests in the common state between copies.
    unsafe {
        list.list
            .ResourceBarrier(&[crate::host::transition(buffer, common, written)]);
        for (index, (of_written, _)) in through.parts.iter().enumerate() {
            list.list
                .CopyTextureRegion(&rows(of_written), 0, 0, 0, &part(from, index), None);
        }
        list.list
            .ResourceBarrier(&[crate::host::transition(buffer, written, read)]);
        let [ahead, behind] = crate::barriers::around_alias_write(to);
        crate::barriers::record_global(list, None, &[ahead]);
        for (index, (_, of_read)) in through.parts.iter().enumerate() {
            list.list
                .CopyTextureRegion(&part(to, index), 0, 0, 0, &rows(of_read), None);
        }
        crate::barriers::record_global(list, None, &[behind]);
        list.list
            .ResourceBarrier(&[crate::host::transition(buffer, read, common)]);
    }
    crate::barriers::mark_dirty(list, crate::barriers::DIRTY_COPY);
}

#[cfg(test)]
mod alias_cache_tests {
    use super::{Arc, HashMap, cache_created};

    #[test]
    fn release_during_creation_leaves_no_cached_buffer() {
        let mut map = HashMap::new();
        let created = Arc::new(1);
        let (selected, displaced) = cache_created(&mut map, 7, created.clone(), 2, 3, |v| *v == 1);
        assert!(Arc::ptr_eq(&selected, &created));
        assert!(displaced.is_none());
        assert!(map.is_empty());

        let stale = Arc::new(0);
        map.insert(7, stale.clone());
        let (selected, displaced) = cache_created(&mut map, 7, created.clone(), 2, 3, |v| *v == 1);
        assert!(Arc::ptr_eq(&selected, &created));
        assert!(displaced.is_some_and(|old| Arc::ptr_eq(&old, &stale)));
        assert!(map.is_empty());
    }

    #[test]
    fn concurrent_miss_reuses_fitting_winner_even_across_release() {
        for generation in [2, 3] {
            let winner = Arc::new(1);
            let mut map = HashMap::from([(7, winner.clone())]);
            let (selected, displaced) =
                cache_created(&mut map, 7, Arc::new(1), 2, generation, |v| *v == 1);
            assert!(Arc::ptr_eq(&selected, &winner));
            assert!(displaced.is_none());
            assert!(Arc::ptr_eq(&map[&7], &winner));
        }
    }

    #[test]
    fn concurrent_miss_replaces_non_fitting_entry_once() {
        let stale = Arc::new(0);
        let mut map = HashMap::from([(7, stale.clone())]);
        let created = Arc::new(1);
        let (selected, displaced) = cache_created(&mut map, 7, created.clone(), 2, 2, |v| *v == 1);
        assert!(Arc::ptr_eq(&selected, &created));
        assert!(Arc::ptr_eq(&map[&7], &created));
        assert!(displaced.is_some_and(|old| Arc::ptr_eq(&old, &stale)));
        assert_eq!(Arc::strong_count(&stale), 1);
    }
}

#[cfg(test)]
mod alias_layout_tests {
    use super::{alias_parts, through_fits};
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    #[test]
    fn alias_flushes_pending_rt_before_buffer_transitions() {
        use crate::host::pix_test_support::{MockListPixOp::*, mock_host_list, mock_resource};
        use windows::core::Interface;

        let (mut list, log) = mock_host_list();
        list.pending_barriers = crate::barriers::Pending::with_deferred(true);
        let through = super::Through {
            buffer: mock_resource(),
            written: Default::default(),
            read: Default::default(),
            // The mock records barriers but has no CopyTextureRegion slot.
            parts: Vec::new(),
        };
        let buffer = through.buffer.as_raw() as usize;
        let common = D3D12_RESOURCE_STATE_COMMON.0;
        let dest = D3D12_RESOURCE_STATE_COPY_DEST.0;
        let source = D3D12_RESOURCE_STATE_COPY_SOURCE.0;
        crate::barriers::begin_rt(&list, false, [(1, 5)].into_iter());
        let start = log.ops.lock().unwrap().len();
        super::record_alias_copy(&list, &through, &mock_resource(), &mock_resource());
        log.assert_no_failures();
        let ops = log.ops.lock().unwrap();
        assert!(matches!(ops.get(start), Some(Global(_))), "{ops:?}");
        assert_eq!(
            &ops[start + 1..],
            &[
                Transition(buffer, common, dest),
                Transition(buffer, dest, source),
                // Around the write of the view's own texture.
                Barrier(1),
                Barrier(1),
                Transition(buffer, source, common),
            ]
        );
    }

    fn texture(
        format: DXGI_FORMAT,
        levels: u16,
        layers: u16,
        width: u64,
        height: u32,
    ) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: layers,
            MipLevels: levels,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            ..Default::default()
        }
    }

    #[test]
    fn alias_layouts_rebuild_when_source_or_view_changes() {
        let written = texture(DXGI_FORMAT_R32_UINT, 3, 1, 256, 256);
        let read = texture(DXGI_FORMAT_R9G9B9E5_SHAREDEXP, 3, 1, 256, 256);
        assert!(through_fits(&written, &read, &written, &read));

        // Different format of the same texel width at the same address.
        let other_fmt = texture(DXGI_FORMAT_R16G16_FLOAT, 3, 1, 256, 256);
        assert!(!through_fits(&written, &read, &other_fmt, &read));

        // Different mip count on either side.
        let fewer_written = texture(DXGI_FORMAT_R32_UINT, 2, 1, 256, 256);
        assert!(!through_fits(&written, &read, &fewer_written, &read));
        let fewer_read = texture(DXGI_FORMAT_R9G9B9E5_SHAREDEXP, 1, 1, 256, 256);
        assert!(!through_fits(&written, &read, &written, &fewer_read));

        // Different dimensions with the same format and mip count.
        let resized = texture(DXGI_FORMAT_R32_UINT, 3, 1, 128, 256);
        assert!(!through_fits(&written, &read, &resized, &read));

        // Different resource dimension, sample desc, or texture layout.
        let mut as_3d = written;
        as_3d.Dimension = D3D12_RESOURCE_DIMENSION_TEXTURE3D;
        assert!(!through_fits(&written, &read, &as_3d, &read));
        let mut msaa = written;
        msaa.SampleDesc.Count = 4;
        assert!(!through_fits(&written, &read, &msaa, &read));
        let mut row_major = read;
        row_major.Layout = D3D12_TEXTURE_LAYOUT_ROW_MAJOR;
        assert!(!through_fits(&written, &read, &written, &row_major));
    }

    #[test]
    fn alias_layouts_reject_same_part_count_with_different_mip_layer_split() {
        // Both shapes have alias_parts() == 4 and identical mip-0 dimensions,
        // but 2 layers x 2 mips has 128x128 subresources while 4 layers x 1 mip
        // has four 256x256 slices.
        let written_2x2 = texture(DXGI_FORMAT_R32_UINT, 2, 2, 256, 256);
        let read_2x2 = texture(DXGI_FORMAT_R9G9B9E5_SHAREDEXP, 2, 2, 256, 256);
        let written_4x1 = texture(DXGI_FORMAT_R32_UINT, 1, 4, 256, 256);
        let read_4x1 = texture(DXGI_FORMAT_R9G9B9E5_SHAREDEXP, 1, 4, 256, 256);

        assert_eq!(alias_parts(&written_2x2), 4);
        assert_eq!(alias_parts(&written_4x1), 4);
        assert_eq!(alias_parts(&read_2x2), 4);
        assert_eq!(alias_parts(&read_4x1), 4);

        assert!(through_fits(&written_2x2, &read_2x2, &written_2x2, &read_2x2));
        assert!(!through_fits(&written_2x2, &read_2x2, &written_4x1, &read_4x1));
        assert!(!through_fits(&written_2x2, &read_2x2, &written_4x1, &read_2x2));
        assert!(!through_fits(&written_2x2, &read_2x2, &written_2x2, &read_4x1));
    }
}

/// A host copy or resolve writes `resource`: its contents are on the host,
/// not in title memory, which stays as it was (a flag on the resource,
/// `crate::resource::host_wrote`).
pub(crate) fn host_written(resource: This) {
    let new = crate::resource::note_host_written(resource);
    // Diagnostics: where its title memory is, for placed views
    // the title reads that memory through ([`placed_in_host_written`]).
    if new && let Some((at, desc)) = crate::resource::texture_memory(resource) {
        // SAFETY: 56 bytes in the description's layout.
        let words = unsafe { std::ptr::from_ref(&desc).cast::<[u32; 14]>().read_unaligned() };
        let bytes = crate::resource::placed_bytes(&words).unwrap_or(0);
        if !at.is_null() && bytes > 0 {
            HOST_WRITTEN_AT
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(at as u64, (bytes, words[4], words[6], words[7], words[8], resource as usize));
        }
    }
}

/// The title memory of textures the host copied into, by address: bytes
/// and description words 4, 6, 7 and 8 (width, height, layers and levels,
/// format).
static HOST_WRITTEN_AT: Mutex<std::collections::BTreeMap<u64, (u64, u32, u32, u32, u32, usize)>> =
    Mutex::new(std::collections::BTreeMap::new());

/// A texture the title placed at `address` (description words `desc`) was
/// made: says so (the first 200) if it lies in the memory of a texture the host
/// copied into ([`host_written`]). Its own host copy is not where the copy
/// wrote: the copied texels are on the card in the other texture, and only
/// [`alias`] brings them to this view.
pub(crate) fn placed_in_host_written(address: u64, desc: &[u32; 14]) {
    let hit = {
        let map = HOST_WRITTEN_AT.lock().unwrap_or_else(|e| e.into_inner());
        map.range(..=address)
            .next_back()
            .filter(|(at, d)| address < **at + d.0)
            .map(|(at, d)| (*at, *d))
    };
    if let Some((at, (bytes, width, height, layers_levels, format, _))) = hit {
        static SAID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 200 {
            tracing::debug!(
                view_address = format_args!("{address:#x}"),
                view_offset = address - at,
                view_width = desc[4],
                view_height = desc[6],
                view_layers_levels = format_args!("{:#x}", desc[7]),
                view_format = desc[8],
                copied_address = format_args!("{at:#x}"),
                copied_bytes = bytes,
                copied_width = width,
                copied_height = height,
                copied_layers_levels = format_args!("{layers_levels:#x}"),
                copied_format = format,
                "placed textures: a view lies in the memory of a texture the host copied into: its own host copy holds none of what the copy wrote (the first 200)"
            );
        }
    }
}

/// Whether the host GPU wrote `resource` by a copy or resolve
/// ([`host_written`]): its host copy cannot be made again from title
/// memory. `resource` is a live resource.
pub(crate) fn host_wrote(resource: usize) -> bool {
    crate::resource::host_wrote(resource as This)
}

/// The title released a resource.
pub(crate) fn forget(resource: usize) {
    // Its memory may be given to other textures now (one run: most of the
    // lines of `placed_in_host_written` were views in memory a released
    // texture had held).
    HOST_WRITTEN_AT.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, d| d.5 != resource);
    let removed = {
        let mut map = THROUGH.write().unwrap_or_else(|e| e.into_inner());
        THROUGH_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
        map.as_mut().and_then(|map| map.remove(&resource))
    };
    if let Some(through) = removed {
        crate::host::retire(through);
    }
}

/// Diagnostics, since the last line and since the start: uses of a texture
/// the title fills whose host copy no statement fed and no list wrote
/// ([`used`]).
#[cfg(feature = "diagnostics")]
static UNFED: [std::sync::atomic::AtomicU64; 2] = [const { std::sync::atomic::AtomicU64::new(0) }; 2];

/// Diagnostics: a use of title texture `resource`, one the title fills
/// ([`title_written`]): a table's read, a copy's source, the upscaler's
/// input (not the making of a slot). A host copy the title's events feed is
/// counted by them (`crate::texevents::serves`, with its check); one no
/// statement fed and no list wrote holds zeros, and is counted here and
/// named once per description (the first 64): what it is, how it came to
/// be and whether the title's events reach it
/// (`crate::resource::describe_at`). A kind named here in the world is a
/// kind of texture with no statement.
#[cfg(feature = "diagnostics")]
pub(crate) fn used(resource: This) {
    if crate::texevents::serves(resource) || crate::resource::host_wrote(resource) {
        return;
    }
    for n in &UNFED {
        n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let Some((memory, desc)) = crate::resource::texture_memory(resource) else { return };
    let (width, height, slices, levels, format) = desc.brief();
    let shape = format!("{width}x{height}x{slices}, {levels} levels, format {format}");
    {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        if seen.len() >= 64 || seen.contains(&shape) {
            return;
        }
        seen.push(shape.clone());
    }
    tracing::debug!(
        frame = crate::frame::current(),
        address = format_args!("{:#x}", memory as usize),
        texture = %crate::resource::describe_at(memory as u64, Some(resource)),
        "a texture used before any statement of the title's or copy on the card reached it, of a description not \
         named yet: {shape}"
    );
}

/// Diagnostics: the line of [`used`], per frame since the last.
#[cfg(feature = "diagnostics")]
pub(crate) fn unfed_line(frames: f64) {
    use std::sync::atomic::Ordering::Relaxed;
    tracing::debug!(
        "  textures used before any statement of the title's or copy on the card reached them (a table's read, a \
         copy's source, the upscaler's input; their host copies hold zeros) per frame: {:.2}, since the start {}",
        UNFED[0].swap(0, Relaxed) as f64 / frames,
        UNFED[1].load(Relaxed),
    );
}

/// Whether a host texture's contents are the title's to state (it fills
/// them itself): a texture the host GPU does not render to or write.
#[cfg(feature = "diagnostics")]
pub(crate) fn title_written(texture: &ID3D12Resource) -> bool {
    const TARGET_DEPTH_UNORDERED: i32 = 0x7;
    // SAFETY: a live resource.
    unsafe { texture.GetDesc() }.Flags.0 & TARGET_DEPTH_UNORDERED == 0
}

/// One subresource to detile into upload memory: the title's level and
/// array slice, and where its rows go (the footprint's offset is from
/// `data`) with their count.
pub(crate) struct Part {
    pub(crate) mip: u32,
    pub(crate) slice: u32,
    pub(crate) footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    pub(crate) rows: u32,
}

/// Returns the padded byte span `RowPitch * rows * Depth` that
/// [`detile_into`] slices mutably for one subresource part.
///
/// `GetCopyableFootprints` omits trailing row padding on the last row of the
/// last subresource, whereas [`detile_into`] builds a `&mut [u8]` covering
/// every pitched row across all depth slices.
pub(crate) fn part_slice_bytes(
    footprint: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: u32,
) -> Option<u64> {
    u64::from(footprint.Footprint.RowPitch)
        .checked_mul(u64::from(rows))?
        .checked_mul(u64::from(footprint.Footprint.Depth))
}

/// Returns the minimum upload byte capacity required to hold `base_bytes`
/// and every part's padded `[Offset, Offset + part_slice_bytes)` slice for
/// [`detile_into`].
pub(crate) fn detile_upload_bytes(base_bytes: u64, parts: &[Part]) -> Option<u64> {
    parts.iter().try_fold(base_bytes, |max_end, p| {
        let slice_bytes = part_slice_bytes(&p.footprint, p.rows)?;
        let end = p.footprint.Offset.checked_add(slice_bytes)?;
        Some(max_end.max(end))
    })
}

/// Detiles the subresources `parts` of a texture laid out as `layout` from
/// `tiled` (its memory from the start, at least as far as the levels named
/// reach) into upload memory at `data`. False if one could not be detiled
/// (said once).
///
/// Callers must size the allocation at `data` with [`detile_upload_bytes`] (or
/// [`part_slice_bytes`] per part) so every padded row slice stays in bounds.
pub(crate) fn detile_into(layout: &larp_formats::texture::Layout, tiled: &[u8], data: *mut u8, parts: &[Part]) -> bool {
    let _zone = larp_tracy::zone!("texture: detile");
    if parts.is_empty() {
        return true;
    }
    if data.is_null() {
        once!(desc = ?layout.desc, "texture of a title event not detiled");
        return false;
    }
    for p in parts {
        let f = p.footprint.Footprint;
        let Some((offset, len, depth_pitch)) =
            part_slice_bytes(&p.footprint, p.rows).and_then(|slice_bytes| {
                let end = p.footprint.Offset.checked_add(slice_bytes)?;
                if end > isize::MAX as u64 {
                    return None;
                }
                let offset = usize::try_from(p.footprint.Offset).ok()?;
                let len = usize::try_from(slice_bytes).ok()?;
                let depth_pitch = (f.RowPitch as usize).checked_mul(p.rows as usize)?;
                Some((offset, len, depth_pitch))
            })
        else {
            once!(
                mip = p.mip,
                slice = p.slice,
                desc = ?layout.desc,
                "texture of a title event not detiled"
            );
            return false;
        };
        let pitch = f.RowPitch as usize;
        // SAFETY: callers size upload memory with `detile_upload_bytes` /
        // `part_slice_bytes` so `[offset, offset + len)` lies within the
        // mapped allocation at `data`, and `isize::MAX` bounds were checked.
        let linear = unsafe { std::slice::from_raw_parts_mut(data.add(offset), len) };
        if let Err(e) = layout.detile(tiled, p.mip, p.slice, linear, pitch, depth_pitch) {
            once!(
                ?e,
                mip = p.mip,
                slice = p.slice,
                desc = ?layout.desc,
                "texture of a title event not detiled"
            );
            return false;
        }
    }
    true
}

/// Whether `[at, at + len)` is committed memory (streamed textures may be
/// unmapped until their pages arrive).
pub(crate) fn committed(at: *const u8, len: usize) -> bool {
    if len == 0 {
        return true;
    }
    let (there, of) = readable(at as usize, len, true);
    there == of
}

// The two questions above and below are not put to `VirtualQuery`, which
// answers with the length of the run of pages in the same state, found by
// walking the page tables to the run's end: 8.8 ms for one question in the
// title's 1.1 GB block (round 6). Asked three or more times for each of
// 3,000 textures a frame, the walks took 208-264 ms a frame, and
// the submitting thread's write-watch askings waited behind them (one run:
// 8-22 askings a frame of 6-21 ms each, 46-172 ms).

/// Of the kernel's pages that hold `[at, at + len)` (`len > 0`): how many
/// can be read, and how many there are; with `all`, it stops at the first
/// that cannot. One question to the kernel for up to 256 pages at once
/// (`QueryWorkingSetEx`: the state of each page asked about, no walk); a
/// page not in the working set may still be there (never touched, or
/// trimmed), and a one-byte read through the kernel says.
/// A page that is committed and may not be read counts as not there, which
/// is what the callers ask for: they read or write the memory next.
fn readable(at: usize, len: usize, all: bool) -> (usize, usize) {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    const KERNEL_PAGE: usize = 4096;
    let (first, last) = (at / KERNEL_PAGE, at.saturating_add(len - 1) / KERNEL_PAGE);
    let of = last - first + 1;
    let mut there = 0;
    // SAFETY: plain data.
    let mut info: [PSAPI_WORKING_SET_EX_INFORMATION; 256] = unsafe { std::mem::zeroed() };
    let mut page = first;
    while page <= last {
        let n = (last - page + 1).min(info.len());
        for (i, entry) in info[..n].iter_mut().enumerate() {
            entry.VirtualAddress = ((page + i) * KERNEL_PAGE) as *mut _;
        }
        // SAFETY: `n` entries of the size given; our own process.
        let asked = unsafe {
            K32QueryWorkingSetEx(
                GetCurrentProcess(),
                info.as_mut_ptr().cast(),
                (n * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
            )
        } != 0;
        for (i, entry) in info[..n].iter().enumerate() {
            // Bit 0 of the answer: the page is in the working set.
            // SAFETY: plain data the query filled in.
            let valid = asked && unsafe { entry.VirtualAttributes.Flags } & 1 != 0;
            let mut byte = [0u8];
            if valid || crate::host::read_into(((page + i) * KERNEL_PAGE) as *const u8, &mut byte) {
                there += 1;
            } else if all {
                return (there, of);
            }
        }
        page += n;
    }
    (there, of)
}

/// How many bytes of `[at, at + len)` are committed memory: all of a
/// texture that is there, some of one streaming in (its smaller mips lie
/// at the start of its memory, and their pages are mapped first), none of
/// one not there. With neither the first nor the last page committed the
/// answer is none without a look at the pages between (two queries).
#[cfg(feature = "diagnostics")]
pub(crate) fn mapped_bytes(at: *const u8, len: usize) -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{K32QueryWorkingSetEx, PSAPI_WORKING_SET_EX_INFORMATION};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    if len == 0 {
        return 0;
    }
    let start = at as usize;
    let end = start.saturating_add(len);
    if !committed(at, 1) && !committed((end - 1) as *const u8, 1) {
        return 0;
    }
    // By 64 KiB block, one page asked of each: the title's memory is
    // mapped in blocks of that size (the console's page), and the
    // answer is a measure of how much of a texture has arrived, not a
    // promise that every byte can be read. By page, a texture half there
    // cost a failed kernel read for each of its missing pages at each
    // asking: 1,663 textures "uploaded in part", asked every frame, took
    // 90-160 ms a frame.
    const BLOCK: usize = 64 << 10;
    const KERNEL_PAGE: usize = 4096;
    let last_byte = start.saturating_add(len - 1);
    let (first, last) = (start / BLOCK, last_byte / BLOCK);
    // SAFETY: plain data.
    let mut info: [PSAPI_WORKING_SET_EX_INFORMATION; 256] = unsafe { std::mem::zeroed() };
    let mut there = 0u64;
    let mut block = first;
    while block <= last {
        let n = (last - block + 1).min(info.len());
        for (i, entry) in info[..n].iter_mut().enumerate() {
            let lo = ((block + i) * BLOCK).max(start);
            entry.VirtualAddress = (lo & !(KERNEL_PAGE - 1)) as *mut _;
        }
        // SAFETY: `n` entries of the size given; our own process.
        let asked = unsafe {
            K32QueryWorkingSetEx(
                GetCurrentProcess(),
                info.as_mut_ptr().cast(),
                (n * size_of::<PSAPI_WORKING_SET_EX_INFORMATION>()) as u32,
            )
        } != 0;
        for (i, entry) in info[..n].iter().enumerate() {
            let base = (block + i) * BLOCK;
            let lo = base.max(start);
            let hi = base.saturating_add(BLOCK).min(end);
            let probe = (lo & !(KERNEL_PAGE - 1)) as *const u8;
            // SAFETY: plain data the query filled in.
            let valid = asked && unsafe { entry.VirtualAttributes.Flags } & 1 != 0;
            let mut byte = [0u8];
            if valid || crate::host::read_into(probe, &mut byte) {
                there += (hi - lo) as u64;
            }
        }
        block += n;
    }
    there
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_part(offset: u64, pitch: u32, rows: u32, depth: u32) -> Part {
        Part {
            mip: 0,
            slice: 0,
            footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: offset,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    RowPitch: pitch,
                    Depth: depth,
                    ..Default::default()
                },
            },
            rows,
        }
    }

    #[test]
    fn part_slice_bytes_and_detile_upload_bytes_include_last_row_padding() {
        let one_by_one = test_part(0, 256, 1, 1);
        assert_eq!(part_slice_bytes(&one_by_one.footprint, one_by_one.rows), Some(256));
        assert_eq!(detile_upload_bytes(4, &[one_by_one]), Some(256));

        let tex_32 = test_part(0, 256, 32, 1);
        assert_eq!(part_slice_bytes(&tex_32.footprint, tex_32.rows), Some(8_192));
        assert_eq!(detile_upload_bytes(8_064, &[tex_32]), Some(8_192));

        let tex_64 = test_part(0, 256, 64, 1);
        assert_eq!(part_slice_bytes(&tex_64.footprint, tex_64.rows), Some(16_384));
        assert_eq!(detile_upload_bytes(16_384, &[tex_64]), Some(16_384));

        let multi = [test_part(0, 256, 1, 1), test_part(512, 256, 1, 1)];
        assert_eq!(detile_upload_bytes(516, &multi), Some(768));
        assert_eq!(detile_upload_bytes(1_024, &multi), Some(1_024));

        let slice_overflow = test_part(0, u32::MAX, u32::MAX, 2);
        assert_eq!(
            part_slice_bytes(&slice_overflow.footprint, slice_overflow.rows),
            None
        );
        assert_eq!(detile_upload_bytes(0, &[slice_overflow]), None);

        let offset_overflow = test_part(u64::MAX - 10, 256, 1, 1);
        assert_eq!(detile_upload_bytes(0, &[offset_overflow]), None);
    }

    #[test]
    fn detile_into_writes_within_detile_upload_bytes_for_short_last_row() {
        use larp_formats::texture::{Desc, Dimension, Layout, Swizzle};

        for (width, height, footprints_bytes, expected_upload) in [
            (1u32, 1u32, 4u64, 256u64),
            (32u32, 32u32, 8_064u64, 8_192u64),
        ] {
            let layout = Layout::new(&Desc {
                dimension: Dimension::Tex2d,
                width,
                height,
                depth: 1,
                mips: 1,
                element_bytes: 4,
                block: 1,
                samples: 1,
                swizzle: Swizzle::LINEAR,
            })
            .expect("valid linear layout");
            let tiled = vec![0xABu8; layout.size as usize];
            let part = test_part(0, 256, height, 1);
            let upload_bytes =
                detile_upload_bytes(footprints_bytes, std::slice::from_ref(&part))
                    .expect("upload bytes");
            assert_eq!(upload_bytes, expected_upload);
            let mut dst = vec![0u8; upload_bytes as usize];
            assert!(detile_into(&layout, &tiled, dst.as_mut_ptr(), &[part]));
            let row_bytes = width as usize * 4;
            for row in 0..height as usize {
                let start = row * 256;
                assert!(dst[start..start + row_bytes].iter().all(|&b| b == 0xAB));
            }
        }
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn cache_lookup_keeps_a_matching_entry() {
        let cache = RwLock::new(Some(HashMap::from([(7usize, Arc::new(11u32))])));
        let (cached, stale) = cache_lookup(&cache, 7, |value| *value == 11);

        assert_eq!(**cached.as_ref().unwrap(), 11);
        assert!(stale.is_none());
        assert!(cache.read().unwrap().as_ref().unwrap().contains_key(&7));
    }

    #[test]
    fn cache_lookup_removes_a_stale_entry_for_retirement() {
        let cache = RwLock::new(Some(HashMap::from([(7usize, Arc::new(11u32))])));
        let (cached, stale) = cache_lookup(&cache, 7, |value| *value == 12);

        assert!(cached.is_none());
        assert_eq!(*stale.unwrap(), 11);
        assert!(cache.read().unwrap().as_ref().unwrap().is_empty());
    }

    #[test]
    fn cache_lookup_miss_does_not_initialize_the_map() {
        let cache: RwLock<Option<HashMap<usize, Arc<u32>>>> = RwLock::new(None);
        let (cached, stale) = cache_lookup(&cache, 7, |_| true);

        assert!(cached.is_none());
        assert!(stale.is_none());
        assert!(cache.read().unwrap().is_none());
    }

    #[test]
    fn cache_lookup_allows_parallel_readers() {
        use std::sync::Condvar;
        use std::time::Duration;

        let cache = RwLock::new(Some(HashMap::from([(7usize, Arc::new(11u32))])));
        // (hits inside `fits` now, the most at once). Each hit stays inside
        // `fits`, under the lookup's lock, until a second one is inside as well
        // or the wait runs out. An exclusive lock never shows two.
        let inside = (Mutex::new((0usize, 0usize)), Condvar::new());
        let fits = |value: &u32| {
            let (state, changed) = &inside;
            let mut state = state.lock().unwrap();
            state.0 += 1;
            state.1 = state.1.max(state.0);
            changed.notify_all();
            let (mut state, _) = changed
                .wait_timeout_while(state, Duration::from_secs(5), |s| s.1 < 2)
                .unwrap();
            state.0 -= 1;
            *value == 11
        };
        let hits = std::thread::scope(|scope| {
            let readers = [(); 2].map(|()| scope.spawn(|| cache_lookup(&cache, 7, fits)));
            readers.map(|reader| reader.join().unwrap())
        });

        assert_eq!(
            inside.0.lock().unwrap().1,
            2,
            "two hits were never inside the lookup at once"
        );
        for (cached, stale) in hits {
            assert_eq!(*cached.unwrap(), 11);
            assert!(stale.is_none());
        }
        assert!(cache.read().unwrap().as_ref().unwrap().contains_key(&7));
    }

    #[test]
    fn cache_lookup_keeps_an_entry_that_fits_on_the_recheck() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Stale under the read lock, fitting once the write lock is held: what
        // a lookup sees when another recorder replaced the entry in between.
        let cache = RwLock::new(Some(HashMap::from([(7usize, Arc::new(11u32))])));
        let calls = AtomicUsize::new(0);
        let fits = |value: &u32| calls.fetch_add(1, Ordering::Relaxed) == 1 && *value == 11;
        let (cached, stale) = cache_lookup(&cache, 7, fits);

        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(*cached.unwrap(), 11);
        assert!(stale.is_none());
        assert!(cache.read().unwrap().as_ref().unwrap().contains_key(&7));
    }
}
