//! Streamed mip levels held on the card only, under handles.
//!
//! The title's mip streaming kept the address of a range of its memory in a
//! texture's memory field (+0x18) and in a job entry, read the levels' bytes
//! into that range and made its views at the address. Its functions that did
//! so are replaced whole (`apps/larp` `mips.rs`) and ask this module for a
//! handle where they asked the pager for a range: the levels' bytes pass
//! through a buffer of this module's for the time of their read, are detiled
//! into upload memory and copied into a host texture, and the title's views
//! of the texture are host views of the handle's texture.
//!
//! A mip handle is one range of the title's: a level set the title loads whole
//! into a range of its own ([`Kind::Whole`]: one handle per load), or a
//! texture's in-place memory from its first in-place residency to its
//! release ([`Kind::InPlace`]: the handle stays while the level set changes
//! under it, [`set_levels`]). A piece of a range is named by its offset from
//! the value the title's memory field held for the range; nothing is added
//! to a handle.
//!
//! Every function here may be called on any thread and takes no lock of the
//! title's; none calls into the title. The title's mip functions call them
//! on the stream tick's thread under `g_tex_mip_lock`, the view writers on
//! whatever thread makes or views a texture.
//!
//! **Handles.** Bit 62 ([`HANDLE`]), a generation of 16 bits and an index of
//! 24 bits (bits 24-39 and 0-23); the bits between are 0, as a view's
//! record carries the 40 below them where a placed view has its address
//! (`crate::descriptor` `MIP`). An index goes back to the end of a queue at
//! its handle's release and its generation moves on (never to 0), so a
//! handle used after its release names no record (counted), and generation
//! 0 names none ever: a value of another shape is recorded so.
//!
//! **Changes.** A handle's level set changes only through a change: the
//! hand-out's (the levels from `first`), or one [`set_levels`] opens. Each
//! has a host texture of its own (`crate::texevents::Hosted`, made by the
//! first that needs it) of the levels from its first on, and the new levels
//! (those the handle did not hold before it: all of a hand-out's). A read
//! of the change ([`read_into`]) gets a buffer of the read's size; when all
//! its bytes have landed, the levels of the change whose bytes lie whole in
//! it (by the class layout's offsets, slice after slice) are detiled into
//! upload memory and their uploads into the change's texture queued, on the
//! thread that landed the last bytes. A change is complete when it was
//! [`issued`] and all its buffers are detiled, and the changes of a handle
//! complete in the order they were opened (the first waits for none; a
//! later one for the one before): at completion the levels it keeps are
//! copied on the card from the texture the handle shows (the one before
//! it), its texture becomes the handle's (the registry's entry at the
//! handle, `crate::texevents::handle_shows`), and the slots showing the
//! handle are made again at the next drain, after its copies.
//!
//! A texture per change, where the console mapped pages into one range: a
//! host texture whose levels come and go in place would be a reserved
//! (tiled) one, which Direct3D 12 guarantees at this layer's floor only for
//! a single 2D texture (an array or cube with a full chain needs tier 4, a
//! volume tier 3; vkd3d-proton refuses the same). One path serves every
//! kind. The bytes are detiled on the CPU: detiling on the card would save
//! the CPU's second pass over them, not the buffer.
//!
//! **Levels that did not arrive.** A growth whose reads did not bring every
//! piece of its levels (a read that failed, no upload memory, a piece whole
//! in no read) does not take the place of a complete coarser texture: the
//! handle goes on showing that one. The title counts the levels as resident
//! all the same and reads only the levels above them for its next growth,
//! which would then lack the levels between and fail as well, every time
//! until the title dropped the texture. So [`set_levels`] works out what the
//! handle will hold once its open changes are complete ([`chain_after`]);
//! where that is short of the levels the title counts as held, the change
//! is opened over the missing levels too and the front end is told where
//! they end: it starts its reads there, with the title's own reads of a
//! growth from that level. The same holds for a handle that shows a texture
//! with pieces missing (a first change that lost some), one the host
//! refused, or none. A drop reads nothing: one to the levels the texture
//! shown holds, or coarser, ends the shortfall by itself; one that stays
//! finer leaves the texture shown as it is. A description that is detiled
//! only from a read of its whole image (a volume, a thick or multisampled
//! layout) is asked again only by a growth to level 0, whose reads are then
//! that image. A handle asked again [`AGAIN_TRIES`] times in vain is left
//! as it is until it shows what the title counts (reads that disagree with
//! the layout fail every time). A handle with nothing missing pays a look
//! at its open changes for this, seldom more than one. Counted in every
//! build and said in the periodic line ([`SHORT`]); `LARP_MIP_GAP_REPAIR=0`
//! leaves every growth's reads as the title cuts them.
//!
//! **Completion.** A buffer's bytes land in pieces (a read is cut into
//! requests that finish on several workers in any order): each request
//! that names memory in a buffer says so when it ends ([`landed`], with the
//! bytes of its destination), and the buffer is complete when every byte of
//! it has landed. A byte two requests bring (requests that overlap, or one
//! said twice) counts once, and is said: the sizes said adding up to the
//! buffer's is no completion, as bytes no request has written yet would be
//! detiled. The storage queue writes a request's status entry after that
//! call, so a change is complete, and its copies queued, before the title's
//! poll can see its reads done.
//!
//! **Order.** The uploads, card copies and exchanges are one list in the
//! order they were queued (`Host::texture_send`, ahead of the submission's
//! lists): a change's uploads come before its completion, which comes after
//! the completion of the change before it, so a card copy follows its
//! source's uploads. Until the drain that sends a new texture's copies, a
//! making of a slot showing the handle finds the texture before it
//! (`crate::texevents::handle_shows`), whose copies are ahead of every list
//! sent since; a slot made again is held on its old texture until the
//! new one's copies run before every list that can read it
//! (`crate::texevents::hold`).
//!
//! **Locks.** One lock over the handles and their buffers, taken before the
//! registry's and the upload queue's, never under either. The detiling runs
//! with no lock; what it made is queued under the handles' lock, with the
//! completion that may follow.
//!
//! **Release.** The record goes, and the entry with it
//! (`crate::texevents::handle_released`): the slots showing its texture keep
//! it until their lists have finished (`crate::texevents::linger`), and the
//! texture is retired when no list, slot or queued copy holds it
//! (`crate::host::retire`). Buffers of a released handle are kept until
//! their bytes have landed, and dropped then.
//!
//! A buffer's memory is not dropped with the buffer: what holds it is the
//! buffer (until every byte has landed) and each storage request that names
//! memory in it, from the request's enqueue, where its destination is asked
//! ([`destination`], a [`Hold`]), to its end ([`landed`], or the request
//! dropped unrun). Only then can it be reused, so a request still to
//! start or still writing never writes memory that is gone, whatever the
//! bytes said landed; and while a request holds it no other buffer is made
//! at its address, so a request's end names its own buffer.
//!
//! **Kept textures.** A mip handle's texture is named by its content
//! ([`Name`]): the hash of its mip file's path (the file record's +36), the
//! texinfo's index in that file, and the first title level it holds; what
//! names the bytes of a level set for the whole run.
//! Not the file's index or the texinfo's address (reused
//! after an unregister), not the texture's key alone (two files may hold
//! it). The name has no kind: a level's texels on the card are the same
//! whichever read brought them, whole or in place, shifted or not (the
//! host texture of a description and first level is one shape,
//! `crate::texevents::handle_shape`; the kind and `shifted` change only
//! where the read's bytes lie, which the detiling undoes). That is a
//! premise, checked by `LARP_KEPT_CHECK` ([`kept_check`]).
//!
//! The store ([`Store`], under the handles' lock) indexes every complete
//! such texture on the card by its name, with its users: the handles that
//! show it and the open changes that took it. A texture enters it when a
//! change that made it completes with every piece of its levels in it (its
//! own reads and the card copies of the levels it keeps, from a texture
//! that was whole too); one of a name whose texture a handle shows already
//! is shown, not indexed, and retired as before. A texture whose users are
//! gone is kept (the kept side): where it was retired before, at its
//! handle's release and when a completed change puts another texture in
//! its place. One the host never made is not kept; one the title's CPU
//! reads (`cpu_read`) is never named. Loaded handles have no name.
//!
//! Where a change is opened ([`hand_out`], [`set_levels`]) the store is
//! asked for the name at the change's first level. Found (shown, or kept:
//! the kept one goes back to the shown side), the change takes that
//! texture as a user: no buffer, no read, no detiling, no upload, no card
//! copy, and it is complete when it is [`issued`] (in its turn among the
//! handle's changes, as a drop in place is). The front end asks
//! ([`wants_reads`]) and makes no storage read for such a change; the
//! job's stamp, lists and the pool's count stay the title's. Not found, the
//! change is as before.
//!
//! The order that makes a found texture safe to show: a texture is in the
//! store only once the change that made it completed, and that change
//! queued every op that writes the texture (its uploads, the card copies
//! into it) before its own exchange, under the queue's lock; nothing writes
//! a texture after that. The found change's exchange is queued after them,
//! so the drain sends the texture's copies (if they are still queued: a
//! texture shown, or kept, before its first drain) ahead of the exchange
//! and of the slots it makes again; the texture's `sent` is its first
//! drain's, kept (`crate::texevents::Hosted::set_sent`), so a slot made
//! to show a texture drained long ago is not held, and one drained in the
//! same submission is held until that submission's lists are behind it, as
//! any new texture. A texture shown by two handles is two registry entries
//! of one `Hosted` (`crate::texevents::handle_shows`): the `Arc` is the
//! card resource and its drain state, shared; what is per entry (its
//! slots, their holds and lingers) is the registry's, by handle.
//!
//! **The limit.** The kept textures are a cache of the card's budget
//! (`crate::cardmem`): they may hold what the target leaves, up to
//! `kept_limit`. Far below the target only this ceiling applies, and the
//! host textures' heaps grow as they fill (`crate::texheap`). Near it they stop
//! growing. Above budget the sweep first tries to empty the thinnest heaps
//! held entirely by the cache. The rest goes least recently kept first until
//! the heaps' free space is the budget's reserve and what the use is past
//! the target less the reserve: `free >= use + reserve - target`, so that
//! what is in use and not free space fits under the target with the
//! reserve, which the next textures take. With the use past the target
//! from other pools that asks for more free space than the reserve, down
//! to nothing kept: a heap all of whose textures went is given back to the
//! system by the allocator. The measure is the heaps' free space and not
//! the system's figure alone, because a dropped texture's piece goes back
//! to its heap and the heap stays while a texture is in it: the memory in
//! use does not fall at once, and dropping while it is above a limit
//! emptied the store (in a driven run with a limit of 15 GB, 3.4 GB of kept
//! textures went in six seconds with the use unchanged, and nothing was
//! kept after). The store checks the budget once a frame when a texture is
//! kept or a submission is sent, and when [`submission`] sees a newer card
//! reading or resamples host memory. The bytes dropped count as free until
//! their textures can have gone. With `LARP_KEPT_BY_NEED` the ceiling is what
//! the target leaves and the reserve is what new textures took lately, until
//! the use is past the budget ([`by_need`]). Nothing a user holds is dropped. The title's
//! pool count never holds a kept texture: the release counts as before.
//!
//! **Loaded handles.** A third kind beside the two above: a loaded
//! texture's (one whose place constructor is `tex_init_loaded_q`, replaced
//! whole in the front end), from its place to its release. Its bytes come
//! with its resource's physical chunk, read into the arena before the place,
//! so the handle is handed out with them ([`hand_out_loaded`]): they are
//! detiled there, on the placing thread, by the full layout of the
//! description, its upload queued with the handle's exchange, and the handle
//! is complete at once and never changes its level set (the mip handles'
//! calls refuse it, counted). Its views are the handle's as for the other
//! kinds. Its texture rests in the shader-read and copy-source states
//! (`crate::texevents::Hosted::for_loaded`): a view and a copy out of it
//! both read it there with no move.
//!
//! The handle lives while the texture's memory field or a resource object
//! of the layer's names it: the field by the front end's word
//! ([`field_names`]: once `tex_create_d3d_resource` returned, and at the
//! replaced `tex_release`), an object from its making at the handle
//! ([`object_asked`], `crate::resource` `at_handle`: its texture is the
//! handle's, which a list moves for a use its resting state does not hold
//! and back before it closes, `HostList::own_use`) to its last Release
//! ([`object_gone`]). One that nothing names when the field is first said
//! is released there, counted.
//!
//! A CPU reader's image of a level ([`level_image`]) is made when it
//! asks, since which textures are read is known only then: from the
//! upload memory while the upload has not gone to the queue, else by a copy
//! on the card into a read-back buffer that the asking thread waits for. A
//! texture with an object is refused there (said): its state between lists
//! is the title's lists' to change.
//!
//! The arena pages that hold nothing but loaded textures' bytes are given
//! up at the end of the place ([`placed_pages`], `crate::streamed::placed`):
//! the ranges handed out on the placing thread are noted until then.
//!
//! **Premises.** What the design takes from the title and could be wrong is
//! counted and said once per kind in every build, with the counts in the
//! periodic line ([`line`]): a handle not known, or used after its release;
//! a view or object of another description than the handle's; bytes
//! landing past a buffer, at a handle, or twice in a buffer (requests that
//! overlap); a buffer never completed (a view naming levels whose
//! reads have not landed, a release with reads still to land, a read that
//! failed); a level's place in the layout disagreeing with a read's or a
//! loaded texture's bytes or size; a read with no change open; a handle of
//! one kind used as the other; an object at a loaded handle in a layout
//! that writes, or mapped; a texture view or object in a resource's chunk
//! of the streaming arena;
//! a CPU reader's texture with an object; a level not read back; pages the
//! system would not take back; of the kept textures: a mip texture with no
//! name; a name found with another description than the change's (the name
//! does not name one texture); a read made for a change answered from the
//! store; levels detiled again that differ from what filled the found
//! texture (`LARP_KEPT_CHECK`); no budget reported for the card.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use windows::Win32::Graphics::Direct3D12::*;

use crate::descriptor::View;
use crate::texevents::{Hosted, Shape, TextureLock};

mod landed_ranges;
use landed_ranges::LandedRanges;

/// The bit every handle has set and no address has.
pub const HANDLE: u64 = 1 << 62;

/// Whether `value`, read where the title keeps a texture's memory, is a
/// handle (of this module's making or not: [`view`] and the others count one
/// they do not know).
pub const fn is_handle(value: u64) -> bool {
    value & HANDLE != 0
}

/// Bits of a handle's index, and of its generation above it.
const INDEX_BITS: u32 = 24;
const GENERATION_BITS: u32 = 16;
/// The bits of a handle a view's record carries (`crate::descriptor`).
pub(crate) const RECORD_BITS: u32 = INDEX_BITS + GENERATION_BITS;
const RECORD_MASK: u64 = (1 << RECORD_BITS) - 1;

fn handle_of(index: u32, generation: u16) -> u64 {
    HANDLE | u64::from(generation) << INDEX_BITS | u64::from(index)
}

/// The index and generation of `value`, if it has a handle's shape.
fn parts(value: u64) -> Option<(u32, u16)> {
    if !is_handle(value) || value & !(HANDLE | RECORD_MASK) != 0 {
        return None;
    }
    Some(((value & ((1 << INDEX_BITS) - 1)) as u32, (value >> INDEX_BITS) as u16))
}

/// The bits a view's record carries for `value` (a handle where a view's
/// address was): a value of another shape is recorded with generation 0,
/// which no handle has.
pub(crate) fn to_record(value: u64) -> u64 {
    match parts(value) {
        Some(_) => value & RECORD_MASK,
        None => value & ((1 << INDEX_BITS) - 1),
    }
}

/// The handle a view's record names by [`to_record`]'s bits.
pub(crate) fn from_record(bits: u64) -> u64 {
    HANDLE | bits & RECORD_MASK
}

/// What a handle stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A level set read whole into a range of its own (the title's fresh
    /// range): the levels from `first` on, laid out from offset 0.
    Whole,
    /// A texture's in-place memory: every level at its place in the full
    /// layout, per slice, of which the levels from `first` on are resident.
    InPlace,
}

/// A range the title asks for.
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub kind: Kind,
    /// The title's texinfo (its address: a name for the diagnostics).
    pub texinfo: usize,
    /// The class's key (the class table entry's first qword).
    pub class: u64,
    /// The console description of the class's full texture, as the title's
    /// `tex_desc_to_d3d_desc_thunk(class + 8, bind 8, allow_swizzle 1)`
    /// writes it and as the title's views of the texture carry it.
    pub desc: [u32; 14],
    /// The first title level (of `desc`'s levels) the range will hold when
    /// its reads have landed.
    pub first: u32,
    /// The bytes the title asked its allocator for.
    pub size: u64,
    /// The title's CPU reads this texture's finest level
    /// ([`cpu_image`]): a plain image of level 0 is kept when it is detiled.
    pub cpu_read: bool,
    /// A whole range whose bytes are the image of the description shifted
    /// to start at `first` (width and height halved `first` times, `first`
    /// levels fewer), not a prefix of the full description's image: the
    /// title's cube view of a whole range (`desc_rewrite_texture_srv_mip_range`
    /// 0x144ECC6C6), whose faces lie one such image apart.
    pub shifted: bool,
    /// What names its content but the first level ([`Name`]); none where
    /// the front end found no file record for the texinfo.
    pub content: Option<Content>,
}

/// A mip texture's content but its first level: the hash of its mip file's
/// path (the file record's +36) and the texinfo's index in that file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Content {
    pub path: u32,
    pub index: u32,
}

/// What names a mip handle's texture: its content and the first title level
/// it holds (module comment, "Kept textures").
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Name {
    path: u32,
    index: u32,
    first: u32,
}

/// With [`kept_check`]: a hash of the detiled bytes of each (level, slice)
/// piece of a texture, with the kind and `shifted` of the handle whose read
/// brought it.
type Hashes = BTreeMap<(u32, u32), (u64, Kind, bool)>;

fn piece_bounds(layout: &larp_formats::texture::Layout, new: (u32, u32)) -> (std::ops::Range<u32>, u32) {
    let slices = if layout.desc.dimension == larp_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
    (new.0..new.1.min(layout.desc.mips), slices)
}

/// Small changes need at most one word of coverage. For larger ordinary
/// arrays, group the completed levels by slice without allocating for absent
/// slices. Retain the general sparse representation for other ranges.
enum DonePieces {
    Inline { first: u32, slices: u32, missing: u64 },
    SliceMasks(BTreeMap<u32, u16>),
    Many(BTreeSet<(u32, u32)>),
}

impl DonePieces {
    fn new(levels: std::ops::Range<u32>, slices: u32) -> Self {
        let count = u64::from(levels.end.saturating_sub(levels.start)) * u64::from(slices);
        if count > 64 {
            return if levels.end <= u16::BITS {
                Self::SliceMasks(BTreeMap::new())
            } else {
                Self::Many(BTreeSet::new())
            };
        }
        let missing = if count == 64 { u64::MAX } else { (1u64 << count) - 1 };
        Self::Inline { first: levels.start, slices, missing }
    }

    fn extend(&mut self, pieces: Vec<(u32, u32)>) {
        match self {
            Self::Inline { first, slices, missing } => {
                for (level, slice) in pieces {
                    if level < *first || slice >= *slices {
                        continue;
                    }
                    // Out-of-range levels have no bit set. Never wrap a
                    // shifted level onto a lower bit, even on malformed input.
                    let bit = u64::from(level - *first) * u64::from(*slices) + u64::from(slice);
                    if bit < 64 {
                        *missing &= !(1u64 << bit);
                    }
                }
            }
            Self::SliceMasks(done) => {
                for (level, slice) in pieces {
                    if let Some(bit) = 1u16.checked_shl(level) {
                        *done.entry(slice).or_default() |= bit;
                    }
                }
            }
            Self::Many(done) => done.extend(pieces),
        }
    }

    fn missing(&self, levels: std::ops::Range<u32>, slices: u32) -> usize {
        match self {
            Self::Inline { missing, .. } => missing.count_ones() as usize,
            Self::SliceMasks(done) => {
                // Both construction and completion use the change's fixed
                // piece_bounds. In particular a range ending at 16 includes
                // the highest bit, not a wrapped shift.
                debug_assert!(levels.end <= u16::BITS);
                let from = |level| u16::MAX.checked_shl(level).unwrap_or(0);
                let mask = from(levels.start) & !from(levels.end);
                let expected = levels.len() * slices as usize;
                let present = done.range(..slices)
                    .map(|(_, bits)| (*bits & mask).count_ones() as usize).sum::<usize>();
                expected - present
            }
            Self::Many(done) => {
                // Distinct pairs only. A shifted layout may contribute
                // pieces outside the original change's level interval.
                let expected = levels.len() * slices as usize;
                let present = done.iter().filter(|(level, slice)| levels.contains(level) && *slice < slices).count();
                expected - present
            }
        }
    }
}

/// A change of a handle's level set ([`hand_out`], [`set_levels`]).
struct Change {
    /// Its number in the handle's changes.
    id: u64,
    /// The first title level the handle holds once it is complete.
    first: u32,
    /// The title levels it brings, `[from, to)`: those the handle did not
    /// hold before it (none for a drop).
    new: (u32, u32),
    /// The texture of its levels; none where the layout library does not
    /// know the description, or the host makes no such texture.
    shape: Option<Arc<Shape>>,
    hosted: Option<Arc<Hosted>>,
    /// Its buffers not yet landed and detiled.
    open: u32,
    issued: bool,
    /// The new levels' pieces detiled from its buffers, (level, slice).
    done: DonePieces,
    /// The name of its texture, if the handle's content has one.
    name: Option<Name>,
    /// Its texture was found in the store ([`Store::find`]): the change is
    /// one of its users and reads nothing (but with [`kept_check`]); with
    /// the texture's hashes.
    found: bool,
    found_hashes: Option<Arc<Hashes>>,
    /// With [`kept_check`]: the hashes of the pieces its reads brought.
    hashes: Hashes,
    /// One of its reads failed or brought none of its levels: it will not
    /// hold them all, and a change opened behind it does not count on it
    /// ([`chain_after`]).
    lost: bool,
    /// It was asked to bring levels again that the title counts as held
    /// (module comment, "Levels that did not arrive").
    again: bool,
    /// It was open when the host refused the texture before it: the levels it
    /// keeps were counted on there ([`refused_in`]).
    base_refused: bool,
}

/// A handle's record.
struct Record {
    range: Range,
    /// `range.desc` as the views' descriptions are compared
    /// (`crate::resource::placed_desc_key`).
    key: [u32; 14],
    /// The texture the handle shows (the registry's entry at the handle):
    /// its first title level, shape and texture. None before the first
    /// change is complete.
    shown: Option<(u32, Arc<Shape>, Arc<Hosted>)>,
    /// The name under which the store has the texture shown, if it is the
    /// store's (the handle is one of its users); whether it holds every
    /// piece of its levels; with [`kept_check`], its pieces' hashes.
    shown_name: Option<Name>,
    shown_whole: bool,
    shown_hashes: Option<Arc<Hashes>>,
    /// The first level of the last change opened.
    target: u32,
    /// Changes not complete, oldest first.
    changes: VecDeque<Change>,
    next_change: u64,
    /// The last change completed left the texture shown without levels it
    /// was to hold (module comment, "Levels that did not arrive"), and the
    /// changes that asked for them again and did not bring them either.
    short: bool,
    again_failed: u8,
    /// With `range.cpu_read`: level 0's slices detiled so far, and the
    /// image once they all are.
    cpu_slices: BTreeMap<u32, Vec<u8>>,
    cpu_image: Option<CpuImage>,
    /// A loaded handle's own ([`hand_out_loaded`]); none for a mip handle.
    /// A loaded handle's `range` is its texture as one load: the texture
    /// object for the texinfo, no class, kind [`Kind::Whole`] from level 0,
    /// its bytes' size; it has no changes, and shows its one texture from
    /// its hand-out on.
    loaded: Option<Box<Loading>>,
}

/// A transient buffer: the destination of one read of a handle.
struct Buffer {
    handle: u64,
    /// The change it was asked for; none: its bytes are dropped (a handle
    /// not known, or with no change open).
    change: Option<u64>,
    /// Its place in the range's image (from the value of the memory field).
    offset: u64,
    /// Its bytes: the map's reference, given up when every byte has landed
    /// (module comment, "Release").
    memory: Arc<Memory>,
    /// The pieces said landed ([`landed`]): disjoint ranges from its start,
    /// start to end, those that meet or touch joined; the bytes they cover;
    /// whether a request into it failed.
    landed: LandedRanges,
    covered: usize,
    failed: bool,
    /// With [`kept_check`], a read of a change answered from the store:
    /// what its bytes are compared with.
    check: Option<Box<Check>>,
}

// The storage workers return allocations to the issuing threads. Keep the
// search bounded even for small reads. Never wait for the pool (Drop can
// run under MIPS), and never acquire MIPS while holding the pool.
#[derive(Default)]
struct ReadPool(Mutex<Vec<Box<[u8]>>>);

static READ_POOL: ReadPool = ReadPool(Mutex::new(Vec::new()));

impl ReadPool {
    const LIMIT: usize = 32 << 20;
    const SLOTS: usize = 16;

    fn zeroed(&self, len: usize) -> Box<[u8]> {
        let reused = self.0.try_lock().ok().and_then(|mut pool| {
            let i = pool.iter().rposition(|b| b.len() == len)?;
            Some(pool.swap_remove(i))
        });
        if let Some(mut bytes) = reused {
            // A plain or stored request may write fewer bytes than its
            // destination size. Those gaps must still read as zero.
            bytes.fill(0);
            bytes
        } else {
            vec![0; len].into_boxed_slice()
        }
    }

    fn recycle(&self, bytes: Box<[u8]>, pressure: crate::commit_pressure::CommitPressure) {
        let Ok(mut pool) = self.0.try_lock() else { return };
        if pressure != crate::commit_pressure::CommitPressure::Normal {
            let idle = std::mem::take(&mut *pool);
            drop(pool);
            drop(idle);
        } else if pool.len() < Self::SLOTS && bytes.len() <= Self::LIMIT - pool.iter().map(|b| b.len()).sum::<usize>() {
            pool.push(bytes);
        } else {
            drop(pool);
            drop(bytes);
        }
    }
}

// Copy ops keep their subresource indices until Host::mips_send records them.
// Recycle only after the Op drops; never wait for this pool because that Drop
// can run under MIPS/OPS, and never acquire MIPS while holding the pool.
#[derive(Default)]
struct CopyPool(Mutex<Vec<Vec<(u32, u32)>>>);

static COPY_POOL: CopyPool = CopyPool(Mutex::new(Vec::new()));

impl CopyPool {
    const LIMIT: usize = 1 << 20;
    const SLOTS: usize = 16;
    const MAX_CAPACITY: usize = 8_192;

    fn take(&self, capacity: usize) -> Vec<(u32, u32)> {
        let reused = self.0.try_lock().ok().and_then(|mut pool| {
            let i = pool
                .iter()
                .enumerate()
                .filter(|(_, values)| values.capacity() >= capacity)
                .min_by_key(|(_, values)| values.capacity())
                .map(|(i, _)| i)?;
            Some(pool.swap_remove(i))
        });
        let mut values = reused.unwrap_or_default();
        values.clear();
        if values.capacity() < capacity {
            values.reserve_exact(capacity);
        }
        values
    }

    fn recycle(
        &self,
        mut values: Vec<(u32, u32)>,
        pressure: crate::commit_pressure::CommitPressure,
    ) {
        values.clear();
        let Ok(mut pool) = self.0.try_lock() else { return };
        if pressure != crate::commit_pressure::CommitPressure::Normal {
            let idle = std::mem::take(&mut *pool);
            drop(pool);
            drop(idle);
            drop(values);
        } else {
            let bytes = values.capacity().saturating_mul(std::mem::size_of::<(u32, u32)>());
            let used = pool.iter().fold(0usize, |total, values| {
                total.saturating_add(
                    values.capacity().saturating_mul(std::mem::size_of::<(u32, u32)>()),
                )
            });
            if values.capacity() != 0 && values.capacity() <= Self::MAX_CAPACITY
                && pool.len() < Self::SLOTS
                && bytes <= Self::LIMIT.saturating_sub(used)
            {
                pool.push(values);
            } else {
                drop(pool);
                drop(values);
            }
        }
    }
}

pub(crate) struct CopySubresources(Vec<(u32, u32)>);

impl CopySubresources {
    fn with_capacity(capacity: usize) -> Self {
        Self(COPY_POOL.take(capacity))
    }

    fn push(&mut self, subresource: (u32, u32)) {
        self.0.push(subresource);
    }
}

impl std::ops::Deref for CopySubresources {
    type Target = [(u32, u32)];

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a> IntoIterator for &'a CopySubresources {
    type Item = &'a (u32, u32);
    type IntoIter = std::slice::Iter<'a, (u32, u32)>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl Drop for CopySubresources {
    fn drop(&mut self) {
        COPY_POOL.recycle(
            std::mem::take(&mut self.0),
            crate::commit_pressure::current(),
        );
    }
}

/// A transient buffer's bytes, reusable only after the last reference: the
/// map's, and one per storage request that names memory in them, from the
/// request's enqueue to its end ([`Hold`]).
struct Memory {
    at: *mut u8,
    len: usize,
}

// SAFETY: plain heap memory, written by the storage workers through their
// requests' destinations (each request its own bytes) and read by the
// detiling once every byte has landed.
unsafe impl Send for Memory {}
unsafe impl Sync for Memory {}

impl Memory {
    /// `len` zeroed bytes.
    fn zeroed(len: usize) -> Arc<Memory> {
        let at = Box::into_raw(READ_POOL.zeroed(len)).cast::<u8>();
        Arc::new(Memory { at, len })
    }

    /// The bytes, to read.
    ///
    /// # Safety
    /// Every byte has landed: no request writes them but one that brings
    /// bytes already landed again (said, [`OUTSIDE`]).
    unsafe fn bytes(&self) -> &[u8] {
        // SAFETY: `zeroed`'s allocation, live while `self` is; the caller's.
        unsafe { std::slice::from_raw_parts(self.at, self.len) }
    }
}

impl Drop for Memory {
    fn drop(&mut self) {
        // SAFETY: the box from zeroed, reclaimed only here after the
        // registration and every outstanding storage hold are gone.
        let bytes = unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.at, self.len)) };
        READ_POOL.recycle(bytes, crate::commit_pressure::current());
    }
}

/// What a storage request whose destination lies in a transient buffer
/// holds, from its enqueue ([`destination`]) to its end ([`landed`], or the
/// request dropped unrun): the buffer's memory, and the bytes of it the
/// request writes, `[from, from + len)` from its start.
pub struct Hold {
    memory: Arc<Memory>,
    from: usize,
    len: usize,
}

/// A read made only for [`kept_check`]: the found texture and what filled
/// it, and what the read brings had the change not been found.
struct Check {
    name: Name,
    key: [u32; 14],
    kind: Kind,
    shifted: bool,
    first: u32,
    new: (u32, u32),
    shape: Arc<Shape>,
    hosted: Arc<Hosted>,
    expected: Option<Arc<Hashes>>,
}

/// An index of handles: its next handle's generation and its record.
struct Slot {
    generation: u16,
    record: Option<Record>,
}

#[derive(Default)]
struct Mips {
    slots: Vec<Slot>,
    free: VecDeque<u32>,
    /// By the address of their bytes.
    buffers: BTreeMap<usize, Buffer>,
    store: Store,
}

static MIPS: Mutex<Option<Mips>> = Mutex::new(None);

fn with_mips<R>(f: impl FnOnce(&mut Mips) -> R) -> R {
    // Before the lock: the worker pool that makes textures ahead is started by
    // the run's first call here, not under the locks at its first texture.
    ahead_thread();
    with_locked_mips(MIPS.lock().unwrap_or_else(|e| e.into_inner()), f)
}

// Both handle changes and submissions can evict the last owner of a texture.
// Hosted::drop can enter host retirement and release COM objects.
fn with_locked_mips<R>(guard: std::sync::MutexGuard<'_, Option<Mips>>, f: impl FnOnce(&mut Mips) -> R) -> R {
    let mut guard = TextureLock::new(guard);
    let mips = guard.get_or_insert_with(Mips::default);
    let result = f(mips);
    let deferred = std::mem::take(&mut mips.store.deferred);
    let pending_residency = std::mem::take(&mut mips.store.pending_residency);
    drop(guard);
    drop(deferred);
    crate::texheap::apply_residency_batch(pending_residency);
    result
}

/// Buffers registered and not landed: with none, a request's destination
/// is title memory, with no look at the map ([`destination`]).
static BUFFERS: AtomicU64 = AtomicU64::new(0);

/// What a drain puts on the queue for the handles (`Host::texture_send`),
/// in the order queued.
pub(crate) enum Op {
    /// Detiled levels into a change's texture: per subresource, the
    /// footprint of its bytes in `buffer`, plus upload ring arena & pin.
    Upload {
        into: Arc<Hosted>,
        buffer: ID3D12Resource,
        copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
        arena: Option<usize>,
        pin: Option<crate::staging::Pin>,
    },
    /// Levels a change keeps, from the texture the handle showed into the
    /// change's: (source subresource, destination subresource).
    Copy {
        from: Arc<Hosted>,
        into: Arc<Hosted>,
        subresources: CopySubresources,
    },
    /// `hosted` is the handle's texture from now on: the copies before
    /// this go ahead of the submission whose drain has it, and the slots
    /// showing the handle are made again after them.
    Shows { handle: u64, hosted: Arc<Hosted> },
}
// SAFETY: D3D12 resources are free-threaded, and `Pin` is Send.
unsafe impl Send for Op {}

static OPS: Mutex<Vec<Op>> = Mutex::new(Vec::new());

fn queue(ops: impl IntoIterator<Item = Op>) {
    put(&mut OPS.lock().unwrap_or_else(|e| e.into_inner()), ops);
}

/// Puts `ops` on the queue `queued` (under its lock) and hands the
/// textures they copy into or show to the worker pool that makes them ahead
/// of the drain ([`ahead`]).
fn put(queued: &mut Vec<Op>, ops: impl IntoIterator<Item = Op>) {
    let from = queued.len();
    queued.extend(ops);
    if from == queued.len() {
        return;
    }
    let pressure = crate::commit_pressure::current();
    let card_hot = ahead_card_hot();
    let mut last: Option<&Arc<Hosted>> = None;
    for op in &queued[from..] {
        let hosted = match op {
            Op::Upload { into, .. } | Op::Copy { into, .. } => into,
            Op::Shows { hosted, .. } => hosted,
        };
        // (A change's upload or copies and its showing name one texture.)
        if last.is_none_or(|l| !Arc::ptr_eq(l, hosted)) {
            ahead(hosted, pressure, card_hot);
        }
        last = Some(hosted);
    }
}

/// Maximum workers in the [`ahead`] mip texture pre-creation pool.
const AHEAD_MAX_WORKERS: usize = 4;
/// Places held in the queue of the workers that make textures ahead.
const AHEAD_PLACES: usize = 16384;
/// Textures each of the pool's workers awake is left with before another is
/// woken: a change queues a handful, which one worker that is still warm makes
/// sooner than several woken for one each.
const AHEAD_BACKLOG: usize = 16;

/// Outcome of handing one texture to the `larp-mips-ahead` worker pool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AheadEnqueue {
    /// Queued for a worker (or no worker pool is running).
    Queued,
    /// Already settled before hand-over; no worker needed.
    Settled,
    /// Skipped before queuing because commit pressure is critical.
    CriticalPressure,
    /// Skipped before queuing because cached streaming pressure is elevated.
    CardPressure,
    /// Worker queue had no free slot; left to the drain (`AHEAD_NO_PLACE`).
    NoPlace,
}

/// Reason a speculative mip-ahead job was skipped by a worker instead of
/// making its texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AheadSkip {
    CriticalPressure,
    CardPressure,
    Dropped,
    Settled,
}

/// Counts of speculative mip-ahead jobs skipped instead of making a texture,
/// since the last periodic [`line`].
struct AheadSkipCounters {
    critical_enqueue: AtomicU64,
    critical_worker: AtomicU64,
    card_enqueue: AtomicU64,
    card_worker: AtomicU64,
    dropped: AtomicU64,
    settled: AtomicU64,
}

/// Snapshot of [`AheadSkipCounters`] taken for one periodic report window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AheadSkips {
    critical_enqueue: u64,
    critical_worker: u64,
    card_enqueue: u64,
    card_worker: u64,
    dropped: u64,
    settled: u64,
}

impl AheadSkips {
    fn critical_total(self) -> u64 {
        self.critical_enqueue.saturating_add(self.critical_worker)
    }

    fn card_total(self) -> u64 {
        self.card_enqueue.saturating_add(self.card_worker)
    }

    fn pressure_total(self) -> u64 {
        self.critical_total().saturating_add(self.card_total())
    }

    fn any(self) -> bool {
        self.pressure_total() > 0
            || self.dropped > 0
            || self.settled > 0
    }
}

impl AheadSkipCounters {
    const fn new() -> Self {
        Self {
            critical_enqueue: AtomicU64::new(0),
            critical_worker: AtomicU64::new(0),
            card_enqueue: AtomicU64::new(0),
            card_worker: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            settled: AtomicU64::new(0),
        }
    }

    fn record_enqueue_critical(&self) {
        self.critical_enqueue.fetch_add(1, Relaxed);
    }

    fn record_worker_skip(&self, skip: AheadSkip) {
        match skip {
            AheadSkip::CriticalPressure => self.critical_worker.fetch_add(1, Relaxed),
            AheadSkip::CardPressure => self.card_worker.fetch_add(1, Relaxed),
            AheadSkip::Dropped => self.dropped.fetch_add(1, Relaxed),
            AheadSkip::Settled => self.settled.fetch_add(1, Relaxed),
        };
    }

    fn take(&self) -> AheadSkips {
        AheadSkips {
            critical_enqueue: self.critical_enqueue.swap(0, Relaxed),
            critical_worker: self.critical_worker.swap(0, Relaxed),
            card_enqueue: self.card_enqueue.swap(0, Relaxed),
            card_worker: self.card_worker.swap(0, Relaxed),
            dropped: self.dropped.swap(0, Relaxed),
            settled: self.settled.swap(0, Relaxed),
        }
    }
}

static AHEAD_SKIPS: AheadSkipCounters = AheadSkipCounters::new();

fn ahead_allowed_under(pressure: crate::commit_pressure::CommitPressure) -> bool {
    pressure != crate::commit_pressure::CommitPressure::Critical
}

/// Whether the textures are left to the drains because of the streaming
/// pressure (`LARP_MIP_AHEAD_PRESSURE`, off by default). Their copies are
/// queued already, so this moves their creation to the thread that submits
/// and does not save it; a card over its target stays at this level.
/// Cached, hysteretic streaming pressure: no budget query or allocation lock here.
fn ahead_card_hot() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    ahead_card_hot_at(crate::cardmem::pressure_level(), || {
        *ON.get_or_init(|| larp_core::switch::on("LARP_MIP_AHEAD_PRESSURE"))
    })
}

fn ahead_card_hot_at(level: u32, enabled: impl FnOnce() -> bool) -> bool {
    level >= crate::cardmem::CARD_OVER_MOST && enabled()
}

fn enqueue_ahead<T>(
    item: &Arc<T>,
    settled: bool,
    pressure: crate::commit_pressure::CommitPressure,
    card_hot: bool,
    push: impl FnOnce(Weak<T>) -> bool,
) -> AheadEnqueue {
    if settled {
        return AheadEnqueue::Settled;
    }
    if !ahead_allowed_under(pressure) {
        return AheadEnqueue::CriticalPressure;
    }
    if card_hot {
        return AheadEnqueue::CardPressure;
    }
    if push(Arc::downgrade(item)) {
        AheadEnqueue::Queued
    } else {
        AheadEnqueue::NoPlace
    }
}

fn record_ahead_enqueue(outcome: AheadEnqueue, skips: &AheadSkipCounters, no_place: Option<&AtomicU64>) {
    match outcome {
        AheadEnqueue::Queued | AheadEnqueue::Settled => {}
        AheadEnqueue::CriticalPressure => skips.record_enqueue_critical(),
        AheadEnqueue::CardPressure => {
            skips.card_enqueue.fetch_add(1, Relaxed);
        }
        AheadEnqueue::NoPlace => {
            if let Some(counter) = no_place {
                counter.fetch_add(1, Relaxed);
            }
        }
    }
}

/// Has the `larp-mips-ahead` worker pool make `hosted`'s texture before the
/// drain that sends its copies needs it, so the submitting thread finds it
/// made (`Host::mips_send`). Does not wait for a place in the workers'
/// queue, nor for a worker to make anything: with no place left
/// (diagnostics builds count the missed queue slot), under critical commit
/// pressure or elevated streaming pressure (counted without bumping
/// `AHEAD_NO_PLACE`), or with no pool, the
/// drain makes it as before. The hand-over itself pushes onto a shared queue:
/// it shares the queue mutex with workers' pops and wakes the pool's lead
/// worker if that sleeps, or another past [`AHEAD_BACKLOG`], so it is short,
/// not free. It is sent as a `Weak`, so a texture let go before a worker
/// reaches it is not made and lives no longer.
///
/// Lock order: called under the handles' lock and the queue's ([`OPS`]);
/// the work queue mutex is leaf-only and used only for the hand-over. The
/// workers take neither the handles' lock nor `OPS`: they hold no lock of
/// this module while making a texture.
fn ahead(hosted: &Arc<Hosted>, pressure: crate::commit_pressure::CommitPressure, card_hot: bool) {
    #[cfg(feature = "diagnostics")]
    let no_place = Some(&AHEAD_NO_PLACE);
    #[cfg(not(feature = "diagnostics"))]
    let no_place = None;
    let outcome = enqueue_ahead(hosted, hosted.settled(), pressure, card_hot, |weak| {
        ahead_thread().is_none_or(|queue| queue.push(weak))
    });
    record_ahead_enqueue(outcome, &AHEAD_SKIPS, no_place);
}

type AheadQueue = std::sync::Arc<crate::work_queue::WorkQueue<Weak<Hosted>>>;

fn ahead_pool_workers(logical_cpus: usize, guard: bool) -> usize {
    crate::work_queue::pool_workers_for(guard, logical_cpus, AHEAD_MAX_WORKERS)
}

/// The hand-over to the `larp-mips-ahead` worker pool ([`ahead`]), which the
/// first call starts: `None` when it could not be started. [`with_mips`]
/// calls it ahead of the handles' lock, so the start (once a run) is paid
/// by the run's first call into this module, with no lock of it held, and
/// [`ahead`] finds the pool there.
fn ahead_thread() -> Option<&'static AheadQueue> {
    static POOL: OnceLock<Option<AheadQueue>> = OnceLock::new();
    POOL.get_or_init(|| {
        let cpus = crate::work_queue::available_parallelism();
        let workers = ahead_pool_workers(cpus, crate::work_queue::low_cpu_guard(cpus));
        crate::work_queue::spawn_pool(
            "larp-mips-ahead",
            workers,
            Some(AHEAD_PLACES),
            AHEAD_BACKLOG,
            crate::host::frame_thread,
            |hosted: Weak<Hosted>| {
                if let Err(skip) = make_ahead_of(
                    hosted,
                    crate::commit_pressure::current(),
                    ahead_card_hot(),
                    Hosted::settled,
                    Hosted::make_ahead,
                ) {
                    AHEAD_SKIPS.record_worker_skip(skip);
                }
            },
        )
    })
    .as_ref()
}

/// Textures left to the drain because the queue of the worker pool that makes
/// them ahead had no place ([`ahead`]). Written under the queue's lock
/// ([`OPS`]), so by one thread at a time; in diagnostics builds, for the drain
/// line (`crate::texevents::DrainStats`).
#[cfg(feature = "diagnostics")]
static AHEAD_NO_PLACE: AtomicU64 = AtomicU64::new(0);

/// [`AHEAD_NO_PLACE`] since the start.
#[cfg(feature = "diagnostics")]
pub(crate) fn ahead_no_place() -> u64 {
    AHEAD_NO_PLACE.load(Relaxed)
}

/// One texture for the worker pool that makes textures ahead: made with `make`
/// if commit pressure is not critical, streaming pressure is not elevated, it still
/// lives, and `settled` says none
/// made it yet.
fn make_ahead_of<T>(
    item: Weak<T>,
    pressure: crate::commit_pressure::CommitPressure,
    card_hot: bool,
    settled: impl FnOnce(&T) -> bool,
    make: impl FnOnce(&T),
) -> Result<(), AheadSkip> {
    if !ahead_allowed_under(pressure) {
        return Err(AheadSkip::CriticalPressure);
    }
    if card_hot {
        return Err(AheadSkip::CardPressure);
    }
    let Some(item) = item.upgrade() else { return Err(AheadSkip::Dropped) };
    if settled(&item) {
        return Err(AheadSkip::Settled);
    }
    make(&item);
    Ok(())
}

/// What waits for the submission about to start, in order.
pub(crate) fn take() -> Vec<Op> {
    let _zone = larp_tracy::zone_fine!("mips: take queued operations");
    let ops = std::mem::take(&mut *OPS.lock().unwrap_or_else(|e| e.into_inner()));
    // Measure the queued copies together, with neither MIPS nor OPS held.
    // A normal build needs no driver queries for these counters.
    #[cfg(feature = "diagnostics")]
    for op in &ops {
        if let Op::Copy { into, subresources, .. } = op {
            let bytes = subresources.iter().fold(0u64, |total, &(_, to)| {
                total.saturating_add(footprint(into.desc(), to).map_or(0, |f| f.3))
            });
            add(CARD_COPIES, subresources.len() as u64);
            add(CARD_BYTES, bytes);
        }
    }
    ops
}

/// The record of `handle`, or the premise its use breaks: not of a
/// handle's shape or never handed out ([`UNKNOWN`]), released ([`STALE`]).
fn record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record_in(&mut m.slots, handle)
}

fn prepend_ops(queued: &mut Vec<Op>, mut retry: Vec<Op>) {
    retry.append(queued);
    *queued = retry;
}

/// Returns operations whose host-side make was not ready to try yet to
/// the front of the queue, ahead of work queued since take.
pub(crate) fn requeue(ops: Vec<Op>) {
    if ops.is_empty() {
        return;
    }
    let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
    prepend_ops(&mut queued, ops);
}

#[cfg(test)]
mod requeue_tests {
    use super::{Op, prepend_ops};
    use crate::texevents::Hosted;

    #[test]
    fn retries_precede_operations_queued_after_the_take() {
        let retry = Op::Shows { handle: 1, hosted: Hosted::never_made() };
        let later = Op::Shows { handle: 2, hosted: Hosted::never_made() };
        let mut queued = vec![later];
        prepend_ops(&mut queued, vec![retry]);
        let handles: Vec<_> = queued.iter().map(|op| match op {
            Op::Shows { handle, .. } => *handle,
            _ => 0,
        }).collect();
        assert_eq!(handles, [1, 2]);
    }
}

/// [`record`], in the handles' slots alone (beside the store).
fn record_in(slots: &mut [Slot], handle: u64) -> Result<&mut Record, usize> {
    let (index, generation) = parts(handle).ok_or(UNKNOWN)?;
    let slot = slots.get_mut(index as usize).ok_or(UNKNOWN)?;
    if generation == 0 {
        return Err(UNKNOWN);
    }
    if slot.generation != generation {
        return Err(STALE);
    }
    slot.record.as_mut().ok_or(STALE)
}

/// The host did not publish this replacement. Drop its store hold and
/// make the record stop counting on it; the registry still shows the
/// previous entry until a later replacement is sent.
fn refused_in(store: &mut Store, r: &mut Record, hosted: &Arc<Hosted>) {
    if !r
        .shown
        .as_ref()
        .is_some_and(|(_, _, shown)| Arc::ptr_eq(shown, hosted))
    {
        return;
    }
    if let Some(name) = r.shown_name.take() {
        store.release(name, hosted);
    }
    r.shown_whole = false;
    r.shown_hashes = None;
    for c in &mut r.changes {
        c.base_refused = true;
    }
}

/// A host-side upload or required copy refused these pending shows.
pub(crate) fn refused(shows: &[(u64, &Arc<Hosted>)]) {
    if shows.is_empty() {
        return;
    }
    with_mips(|m| {
        let (store, slots) = (&mut m.store, &mut m.slots);
        for &(handle, hosted) in shows {
            if let Ok(r) = record_in(slots, handle) {
                refused_in(store, r, hosted);
            }
        }
    });
}

/// Opens a change of `r` to the levels from `first` on, bringing `new`:
/// with the store's texture of its name if it has one (no read), else a
/// texture of its own.
fn open_change(store: &mut Store, r: &mut Record, first: u32, new: (u32, u32)) {
    open_change_with(store, r, first, new, Hosted::for_handle);
}

/// [`open_change`], a texture of its own described by `describe`.
fn open_change_with(
    store: &mut Store,
    r: &mut Record,
    first: u32,
    new: (u32, u32),
    describe: impl FnOnce(&Shape) -> Option<Arc<Hosted>>,
) {
    let shape = crate::texevents::handle_shape(&r.key, first);
    let name = r.range.content.filter(|_| !r.range.cpu_read).map(|c| Name { path: c.path, index: c.index, first });
    let found = match (&shape, name) {
        (Some(_), Some(name)) => store.find(name, &r.key, r.range.texinfo),
        _ => None,
    };
    let (hosted, found, found_hashes) = match found {
        Some((hosted, hashes)) => (Some(hosted), true, hashes),
        None => (shape.as_deref().and_then(describe), false, None),
    };
    if shape.is_none() {
        premise(PLACE, || {
            format!(
                "the layout library knows no console layout of texinfo {:#x}'s description (class {:#x}): its levels \
                 are not uploaded",
                r.range.texinfo, r.range.class
            )
        });
    }
    let id = r.next_change;
    r.next_change += 1;
    r.target = first;
    let done = match &shape {
        Some(shape) => {
            let (levels, slices) = piece_bounds(shape.layout(), new);
            DonePieces::new(levels, slices)
        }
        None => DonePieces::new(0..0, 0),
    };
    r.changes.push_back(Change {
        id,
        first,
        new,
        shape,
        hosted,
        open: 0,
        issued: false,
        done,
        name,
        found,
        found_hashes,
        hashes: Hashes::new(),
        lost: false,
        again: false,
        base_refused: false,
    });
}

/// The levels of `r`'s description.
fn levels_of(r: &Record) -> u32 {
    crate::texevents::handle_shape(&r.key, 0).map_or(0, |s| s.layout().desc.mips)
}

/// A handle for `range`, with a host texture of its levels being filled: the
/// change is open until [`issued`]. Never 0.
pub fn hand_out(range: &Range) -> u64 {
    add(if range.kind == Kind::Whole { HANDED_WHOLE } else { HANDED_IN_PLACE }, 1);
    let key = crate::resource::placed_desc_key(&range.desc);
    if range.content.is_none() && !range.cpu_read {
        let texinfo = range.texinfo;
        premise(KEPT_UNNAMED, || format!("texinfo {texinfo:#x} handed out with no name: its textures are not kept"));
    }
    let mut record = Record {
        range: *range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: range.first,
        changes: VecDeque::new(),
        next_change: 0,
        short: false,
        again_failed: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: None,
    };
    let mips = levels_of(&record);
    with_mips(|m| {
        open_change(&mut m.store, &mut record, range.first, (range.first, mips.max(range.first)));
        insert(m, record)
    })
}

/// `record` under a handle of its own: [`HANDLE`] (no record's) when every
/// index is in use.
fn insert(m: &mut Mips, record: Record) -> u64 {
    let index = match m.free.pop_front() {
        Some(i) => i,
        None if m.slots.len() < 1 << INDEX_BITS => {
            m.slots.push(Slot { generation: 1, record: None });
            m.slots.len() as u32 - 1
        }
        None => {
            premise(UNKNOWN, || "every handle index is in use: a handle of no record is handed out".into());
            let_go(&mut m.store, &record);
            return HANDLE;
        }
    };
    let slot = &mut m.slots[index as usize];
    slot.record = Some(record);
    handle_of(index, slot.generation)
}

/// The record of a mip handle, or the premise its use breaks ([`record`]'s,
/// or [`OTHER_KIND`] for a loaded handle).
fn mip_record(m: &mut Mips, handle: u64) -> Result<&mut Record, usize> {
    record(m, handle).and_then(|r| if r.loaded.is_some() { Err(OTHER_KIND) } else { Ok(r) })
}

/// `handle`'s record goes and its index is free: a handle used from now on
/// names no record. Its registry entry leaves with it
/// (`crate::texevents::handle_released`, under the handles' lock: a change
/// that completes on a worker finds the record gone, and shows nothing at
/// the handle again).
fn free(m: &mut Mips, handle: u64) {
    let Some((index, _)) = parts(handle) else { return };
    let Some(slot) = m.slots.get_mut(index as usize) else { return };
    slot.record = None;
    slot.generation = slot.generation.wrapping_add(1).max(1);
    m.free.push_back(index);
    crate::texevents::handle_released(handle);
}

/// The in-place handle's level set becomes the levels from `first` on
/// (fewer than it holds: a growth, whose new levels' reads follow; more: a
/// drop, with no read). The change is open until [`issued`]; the handle
/// shows its levels as before until the change is complete. A change may be
/// opened while an earlier one of the handle still waits for its reads: they
/// complete in the order they were opened.
///
/// `Some(end)`: the handle will not hold every level the title counts as
/// held before this change (module comment, "Levels that did not arrive"),
/// and the change's reads are to bring the levels from `first` up to `end`,
/// not only up to the level the title held: a growth from the levels from
/// `end` on. `None`: the reads as the title cuts them.
pub fn set_levels(handle: u64, first: u32) -> Option<u32> {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            premise(kind, || format!("set_levels({handle:#x}, {first})"));
            return None;
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return None };
        set_levels_in(&mut m.store, r, first, gap_repair(), Hosted::for_handle)
    })
}

/// [`set_levels`] of the record `r`: with `repair`, levels that did not
/// arrive are asked again; the change's own texture is described by
/// `describe`.
fn set_levels_in(
    store: &mut Store,
    r: &mut Record,
    first: u32,
    repair: bool,
    describe: impl FnOnce(&Shape) -> Option<Arc<Hosted>>,
) -> Option<u32> {
    let before = r.target;
    add(if first < before { GROWN } else { SHRUNK }, 1);
    let end = if repair { brought_to(r, first) } else { before.max(first) };
    open_change_with(store, r, first, (first, end), describe);
    let c = r.changes.back_mut()?;
    // (A change answered from the store reads nothing.)
    c.again = end > before.max(first) && !c.found;
    c.again.then_some(end)
}

/// Whether levels that did not arrive are asked again (module comment):
/// `LARP_MIP_GAP_REPAIR`, on unless it is switched off.
fn gap_repair() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::asked("LARP_MIP_GAP_REPAIR") != Some(false))
}

/// How often a handle's missing levels are asked again and do not arrive
/// before it is left as it is: what makes a read fail may make every read of
/// the texture fail (its layout disagreeing with the title's reads), and each
/// try reads the levels from the file again.
const AGAIN_TRIES: u8 = 2;

/// The first title level from which `r` shows a whole texture once its open
/// changes are complete, as far as can be told now (`shown`: that of the
/// texture it shows); none: no whole texture. A change answered from the
/// store shows a whole one. One that reads is counted on unless a read of it
/// is lost already or its reads left pieces out, and only where the levels
/// it keeps are in the texture before it; else that texture stays, as
/// [`complete`] leaves it. A texture the host refused is not counted on: the
/// one before it stays if whole, including behind one of the store that
/// was found while its memory was still pending.
fn chain_after(r: &Record, shown: Option<u32>) -> Option<u32> {
    r.changes.iter().fold(shown, |held, c| {
        let (Some(shape), Some(hosted)) = (&c.shape, &c.hosted) else { return held };
        // A maker can settle while the change still has reads on the way.
        // And an issued change can be complete but waiting behind another.
        if hosted.unmade() {
            return held;
        }
        if !c.found && c.issued && c.open == 0 {
            let (levels, slices) = piece_bounds(shape.layout(), c.new);
            if c.done.missing(levels, slices) != 0 {
                return held;
            }
        }
        let keeps = c.new.1 < shape.layout().desc.mips;
        let whole = c.found || (!c.lost && (!keeps || held.is_some_and(|held| held <= c.new.1)));
        if whole { Some(c.first) } else { held }
    })
}

/// Where the levels a change of `r` to the levels from `first` on brings
/// end: at the level the title held before it (`r.target`; a drop brings
/// none), or at a coarser one where the handle will not hold the levels
/// from there on (module comment, "Levels that did not arrive").
fn brought_to(r: &Record, first: u32) -> u32 {
    let before = r.target;
    if first > before {
        return first;
    }
    let predicted = chain_after(r, held_from(r));
    if predicted.is_some_and(|held| held <= before) {
        return before;
    }
    // Reserve an attempt at opening, not only after its reads finish.
    // Known-lost open repairs may be followed by more growths meanwhile.
    let attempts = usize::from(r.again_failed) + r.changes.iter().filter(|c| c.again).count();
    if attempts >= usize::from(AGAIN_TRIES) {
        return before;
    }
    let Some(full) = crate::texevents::handle_shape(&r.key, 0) else { return before };
    let layout = full.layout();
    let levels = layout.desc.mips;
    let held = predicted.map_or(levels, |held| held.min(levels));
    if held <= before {
        return before;
    }
    // Detiled only from a read of the whole image ([`detile`]): the reads
    // of a growth to level 0 from no level are that image.
    if layout.thick || layout.desc.dimension == larp_formats::texture::Dimension::Tex3d || layout.desc.samples != 1 {
        return if first == 0 { levels } else { before };
    }
    held
}

#[cfg(test)]
mod gap_tests;

/// Whether the front end makes the storage reads of the handle's open
/// change: not for one whose texture was found in the store (but with
/// [`kept_check`], which reads it to compare). A handle not known reads, as
/// before ([`read_into`] counts it).
pub fn wants_reads(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => kept_check() || !r.changes.back().is_some_and(|c| !c.issued && c.found),
        Err(_) => true,
    })
}

/// The front end made no read of `len` bytes for a change answered from
/// the store (counted).
pub fn not_read(len: u64) {
    add(READS_SAVED, 1);
    add(READ_BYTES_SAVED, len);
}

/// The destination of one read of the handle's open change: real memory of
/// `len` bytes, for the bytes the title's memory held from `offset` (from
/// the value of the memory field) on. The title's read is issued with this
/// address; the bytes that land in it are this module's. Never null: for a
/// handle not known, or with no open change, the bytes are dropped when they
/// have landed (counted, said once).
pub fn read_into(handle: u64, offset: u64, len: u64) -> *mut u8 {
    if len == 0 {
        return std::ptr::NonNull::<u8>::dangling().as_ptr();
    }
    add(READS, 1);
    add(READ_BYTES, len);
    // Made (and zeroed) before the lock: every way through below keeps it,
    // and zeroing megabytes under `MIPS` held up the other threads.
    let memory = Memory::zeroed(len as usize);
    with_mips(move |m| {
        let mut check = None;
        let change = match mip_record(m, handle) {
            Err(kind) => {
                premise(kind, || format!("read_into({handle:#x}, {offset:#x}, {len:#x})"));
                None
            }
            Ok(r) => {
                if offset.saturating_add(len) > r.range.size {
                    let size = r.range.size;
                    premise(PLACE, || {
                        format!("a read {offset:#x}+{len:#x} of handle {handle:#x} runs past its range of {size:#x} bytes")
                    });
                }
                let (key, kind, shifted) = (r.key, r.range.kind, r.range.shifted);
                match r.changes.back_mut().filter(|c| !c.issued) {
                    // A change answered from the store: read only for the
                    // check, which the change does not wait for.
                    Some(c) if c.found => {
                        if let (true, Some(name), Some(shape), Some(hosted)) =
                            (kept_check(), c.name, c.shape.clone(), c.hosted.clone())
                        {
                            check = Some(Box::new(Check {
                                name,
                                key,
                                kind,
                                shifted,
                                first: c.first,
                                new: c.new,
                                shape,
                                hosted,
                                expected: c.found_hashes.clone(),
                            }));
                        } else {
                            premise(KEPT_READ, || {
                                format!("read_into({handle:#x}, {offset:#x}, {len:#x}) of a change answered from the store")
                            });
                        }
                        None
                    }
                    Some(c) => {
                        c.open += 1;
                        Some(c.id)
                    }
                    None => {
                        premise(NO_CHANGE, || format!("read_into({handle:#x}, {offset:#x}, {len:#x}) with no change open"));
                        None
                    }
                }
            }
        };
        let at = memory.at;
        m.buffers.insert(
            at as usize,
            Buffer { handle, change, offset, memory, landed: LandedRanges::default(), covered: 0, failed: false, check },
        );
        BUFFERS.fetch_add(1, Relaxed);
        at
    })
}

/// Every read of the handle's open change has been asked for
/// ([`read_into`]): the change is complete when they have all landed, at
/// once if there is none.
pub fn issued(handle: u64) {
    with_mips(|m| {
        if let Err(kind) = mip_record(m, handle).map(|_| ()) {
            return premise(kind, || format!("issued({handle:#x})"));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        match r.changes.iter_mut().rev().find(|c| !c.issued) {
            Some(c) => c.issued = true,
            None => return premise(NO_CHANGE, || format!("issued({handle:#x}) with no change open")),
        }
        advance(&mut m.store, handle, r);
    });
}

/// Whether a read into the handle is still to land (the title's question
/// before it releases or drops: `tex_mip_release_ready_q`,
/// `tex_mip_drop_ready_q` are true when this is false).
pub fn reads_pending(handle: u64) -> bool {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.changes.iter().any(|c| c.open > 0),
        Err(kind) => {
            premise(kind, || format!("reads_pending({handle:#x})"));
            false
        }
    })
}

/// The handle is the title's no longer. Its texture is freed when no
/// submission in flight can read it and no slot shows it.
pub fn release(handle: u64) {
    with_mips(|m| {
        let pending = match mip_record(m, handle) {
            Ok(r) => r.changes.iter().any(|c| c.open > 0),
            Err(kind) => return premise(kind, || format!("release({handle:#x})")),
        };
        if pending {
            premise(UNLANDED, || format!("handle {handle:#x} released with reads still to land (dropped as they land)"));
        }
        add(RELEASED, 1);
        if let Ok(r) = record_in(&mut m.slots, handle) {
            if r.short {
                SHORT[SHORT_NOW].fetch_sub(1, Relaxed);
            }
            let_go(&mut m.store, r);
        }
        free(m, handle);
    });
}

/// The store's textures `r` uses (its found changes', the one it shows) are
/// let go: those no other user holds are kept ([`Store::release`]).
fn let_go(store: &mut Store, r: &Record) {
    for c in r.changes.iter().filter(|c| c.found) {
        if let (Some(name), Some(hosted)) = (c.name, &c.hosted) {
            store.release(name, hosted);
        }
    }
    if let (Some(name), Some((_, _, hosted))) = (r.shown_name, &r.shown) {
        store.release(name, hosted);
    }
}

/// The title's view write for a texture whose memory field is a handle: the
/// arguments of the console's device method 0x230 as the title's view writer
/// built them (`resource` the texture's description, `desc` the view's, with
/// the handle where the address was: words 10 and 11), and the slot. The
/// slot is made at the next submission after the texture's copies; a handle
/// with no texture yet, or not known, gets a null slot.
///
/// # Safety
/// `resource` and `desc` are readable for the call; `slot` is a descriptor
/// slot the title owns, or 0.
pub unsafe extern "system" fn view(resource: *const [u32; 14], desc: *const [u32; 16], slot: u64) {
    if resource.is_null() || desc.is_null() {
        premise(UNKNOWN, || "a view of a handle with no description".into());
        return;
    }
    // SAFETY: the caller's descriptions.
    let (resource, desc) = unsafe { (resource.read_unaligned(), desc.read_unaligned()) };
    view_of(&resource, &desc, slot, false);
}

/// [`view`], also for device method 0x230 called with a handle
/// (`via_device`: a view writer the front end does not replace; counted).
pub(crate) fn view_of(resource: &[u32; 14], desc: &[u32; 16], slot: u64, via_device: bool) {
    let _zone = larp_tracy::zone_fine!("mips: a view of a handle");
    let handle = u64::from(desc[10]) | u64::from(desc[11]) << 32;
    add(if via_device { VIEWS_DEVICE } else { VIEWS }, 1);
    let first = crate::resource::first_mip(desc);
    with_mips(|m| match record(m, handle) {
        Err(kind) => premise(kind, || format!("a view of {handle:#x} at slot {slot:#x}")),
        Ok(r) => {
            if crate::resource::placed_desc_key(resource) != r.key {
                let (texinfo, class) = (r.range.texinfo, r.range.class);
                premise(OTHER_DESC, || {
                    format!(
                        "a view of handle {handle:#x} (texinfo {texinfo:#x}, class {class:#x}) with description \
                         {resource:x?}, not the handle's {:x?}",
                        r.key
                    )
                });
            }
            // Levels below those shown that a change still on its way
            // brings: the title swapped them in before their reads landed.
            if let Some((shown, ..)) = r.shown
                && first < shown
                && r.changes.iter().any(|c| c.first <= first)
            {
                premise(UNLANDED, || {
                    format!("a view of handle {handle:#x} from level {first}, whose reads have not all landed (shown from {shown})")
                });
            }
        }
    });
    if slot != 0 {
        crate::descriptor::write_mip_view(slot, View::Placed(false, *resource, *desc));
    }
}


/// Where a storage request's destination `[at, at + len)` lies.
pub enum Destination {
    /// In title memory (none of this module's).
    Title,
    /// Inside a transient buffer ([`read_into`]): written there, in the
    /// memory the hold keeps until the request has ended ([`landed`]).
    Buffer(Hold),
    /// At a handle, or partly inside a buffer: no memory to write (counted,
    /// said once).
    Refused,
}

/// Where the storage queue writes a request's bytes, asked when the request
/// is enqueued and kept with it to its end (`larp_hle` dstorage
/// `enqueue_request`, `into_destination`, [`landed`]): from then on the
/// request names the memory, so a buffer's memory is held from then on.
pub fn destination(at: usize, len: usize) -> Destination {
    if is_handle(at as u64) {
        premise(OUTSIDE, || format!("a read names {at:#x}+{len:#x}: a handle, as its destination"));
        return Destination::Refused;
    }
    if BUFFERS.load(Relaxed) == 0 {
        return Destination::Title;
    }
    let end = at.saturating_add(len);
    let found = with_mips(|m| {
        let before = m.buffers.range(..=at).next_back().filter(|&(&a, b)| a + b.memory.len > at);
        let after = m.buffers.range(at..end).next().filter(|&(&a, _)| a > at);
        match (before, after) {
            (Some((&a, b)), None) if end <= a + b.memory.len => {
                Some(Destination::Buffer(Hold { memory: b.memory.clone(), from: at - a, len }))
            }
            (None, None) => Some(Destination::Title),
            _ => None,
        }
    });
    found.unwrap_or_else(|| {
        premise(OUTSIDE, || format!("a read into {at:#x}+{len:#x} runs past a mip handle's buffer"));
        Destination::Refused
    })
}

/// A storage request into `into` ended, `ok` or failed (`larp_hle`
/// dstorage, on the worker, before the status entry after it is written).
/// If that lies in a transient buffer, the bytes it names are landed; the
/// buffer whose every byte has then landed is detiled here and its uploads
/// queued, and the changes this completes are completed here. The request's
/// hold on the buffer's memory goes at the end.
pub fn landed(into: Destination, ok: bool) {
    let Destination::Buffer(hold) = into else { return };
    if hold.len == 0 {
        return;
    }
    // The buffer, once all its bytes have landed, with what its change
    // needs for the detiling (or, a read for the check, the found texture).
    enum Work {
        Change { id: u64, shape: Arc<Shape>, hosted: Arc<Hosted>, new: (u32, u32), cpu: bool, image: Image, origin: (Kind, bool) },
        Check(Box<Check>, Image),
    }
    type Image = Option<(Option<larp_formats::texture::Layout>, u32)>;
    let complete = with_mips(|m| {
        // The hold keeps the memory, so no other buffer starts at its
        // address: the entry there, if any, is the hold's buffer. None: every
        // byte of it had landed before, all this request's among them.
        let start = hold.memory.at as usize;
        let (from, len) = (hold.from, hold.len);
        let Some(b) = m.buffers.get_mut(&start) else {
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of a buffer at {start:#x} landed after all its bytes had")
            });
            return None;
        };
        let size = b.memory.len;
        let Some(to) = from.checked_add(len).filter(|&to| to <= size) else {
            // (Not by `destination`, which refuses it: its bytes are not
            // counted.)
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!("a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} runs past it")
            });
            return None;
        };
        let (added, twice) = b.landed.add(from, to);
        b.covered += added;
        b.failed |= !ok;
        if twice {
            let handle = b.handle;
            premise(OUTSIDE, || {
                format!(
                    "a request of {len:#x} bytes at {from:#x} of handle {handle:#x}'s buffer of {size:#x} brings bytes \
                     that had landed (requests that overlap): counted once"
                )
            });
        }
        if b.covered < size {
            return None;
        }
        let mut b = m.buffers.remove(&start)?;
        BUFFERS.fetch_sub(1, Relaxed);
        let handle = b.handle;
        if b.failed {
            premise(UNLANDED, || format!("a read into handle {handle:#x}'s buffer failed: its levels are not uploaded"));
        }
        // A read for the check alone: compared whether the handle lives or
        // not, with no change to wait for it.
        if let Some(check) = b.check.take() {
            if b.failed {
                return None;
            }
            let image = (check.shifted && check.first > 0).then(|| (shifted_layout(&check.key, check.first), check.first));
            return Some((b, Work::Check(check, image)));
        }
        let Ok(r) = record_in(&mut m.slots, handle) else { return None };
        let id = b.change?;
        let cpu = r.range.cpu_read;
        let origin = (r.range.kind, r.range.shifted);
        let c = r.changes.iter_mut().find(|c| c.id == id)?;
        if let (Some(shape), Some(hosted), false) = (c.shape.clone(), c.hosted.clone(), b.failed) {
            let image = (r.range.shifted && c.first > 0).then(|| (shifted_layout(&r.key, c.first), c.first));
            return Some((b, Work::Change { id, shape, hosted, new: c.new, cpu, image, origin }));
        }
        // (Nothing to detile: the change goes on without it.)
        c.lost = true;
        c.open -= 1;
        advance(&mut m.store, handle, r);
        None
    });
    let Some((b, work)) = complete else { return };
    let handle = b.handle;
    let shifted_image = |image: Image| match image {
        Some((Some(layout), first)) => Some((layout, first)),
        Some((None, first)) => {
            premise(PLACE, || {
                format!(
                    "the layout library knows no console layout of handle {handle:#x}'s description shifted to level \
                     {first}: its read is detiled by the full one"
                )
            });
            None
        }
        None => None,
    };
    // SAFETY: every byte of it has landed.
    let bytes = unsafe { b.memory.bytes() };
    let (id, d, shape, new, origin) = match work {
        Work::Check(check, image) => {
            let image = shifted_image(image);
            let d = detile(&check.shape, &check.hosted, check.new, b.offset, bytes, false, image.as_ref(), DETILED_BYTES, true);
            // (Its upload is not queued: the found texture stays as it is.)
            compare(&check, handle, &d.hashes);
            return;
        }
        Work::Change { id, shape, hosted, new, cpu, image, origin } => {
            let image = shifted_image(image);
            let d = detile(&shape, &hosted, new, b.offset, bytes, cpu, image.as_ref(), DETILED_BYTES, kept_check());
            (id, d, shape, new, origin)
        }
    };
    if d.misplaced {
        let (offset, size) = (b.offset, b.memory.len);
        premise(PLACE, || {
            format!(
                "a read {offset:#x}+{size:#x} of handle {handle:#x} does not hold whole the levels {}..{} it brings where \
                 the layout puts them (size {:#x}, slice size {:#x}, {} slices, {:?}, thick {}, {} samples): what it \
                 does not hold whole is not uploaded",
                new.0,
                new.1,
                shape.layout().size,
                shape.layout().slice_size,
                shape.layout().slices,
                shape.layout().desc.dimension,
                shape.layout().thick,
                shape.layout().desc.samples,
            )
        });
    }
    // The buffer goes here, its bytes in upload memory: the map's reference
    // to its memory with it, which the memory outlives while a request still
    // holds it.
    drop(b);
    with_mips(|m| {
        let Ok(r) = record_in(&mut m.slots, handle) else { return };
        // Queued under the handles' lock, before a completion it allows.
        if let Some(upload) = d.upload {
            queue([upload]);
        }
        for (slice, image) in d.cpu {
            r.cpu_slices.insert(slice, image);
        }
        if r.range.cpu_read && r.cpu_image.is_none() {
            r.cpu_image = cpu_image_of(r, &shape);
        }
        let Some(c) = r.changes.iter_mut().find(|c| c.id == id) else { return };
        c.lost |= d.misplaced || d.done.is_empty();
        c.done.extend(d.done);
        c.hashes.extend(d.hashes.into_iter().map(|(piece, hash)| (piece, (hash, origin.0, origin.1))));
        c.open -= 1;
        advance(&mut m.store, handle, r);
    });
}

/// `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`.
const PLACEMENT: u64 = 512;

/// What a buffer's detiling made.
struct Detiled {
    upload: Option<Op>,
    /// The upload memory's mapping, from the start of its buffer (the
    /// footprints' offsets are from there): null with no upload.
    base: *const u8,
    /// The pieces detiled, (level, slice).
    done: Vec<(u32, u32)>,
    /// A level the change brings lies partly in the buffer, or none whole.
    misplaced: bool,
    /// Level 0's slices as plain images, for [`cpu_image`].
    cpu: Vec<(u32, Vec<u8>)>,
    /// Asked for ([`kept_check`]): a hash of each piece detiled, (level,
    /// slice).
    hashes: Vec<((u32, u32), u64)>,
}

type DetilePart = (u32, u32, u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64);

/// Reserve the result vectors from the exact parts that survived layout checks.
fn reserve_detile_outputs(d: &mut Detiled, parts: &[DetilePart], hashes: bool, cpu: bool) {
    d.done.reserve(parts.len());
    if hashes {
        d.hashes.reserve(parts.len());
    }
    if cpu {
        d.cpu
            .reserve(parts.iter().filter(|part| part.0 == 0).count());
    }
}

/// A hash of a piece detiled into upload memory at `data` (its footprint's
/// offset from there): the bytes of its rows, not the rows' padding.
///
/// # Safety
/// `data` holds the footprint.
unsafe fn piece_hash(data: *const u8, f: &D3D12_PLACED_SUBRESOURCE_FOOTPRINT, rows: u32, row_bytes: u64) -> u64 {
    let mut h = blake3::Hasher::new();
    let (rows, pitch) = (rows as usize, f.Footprint.RowPitch as usize);
    for row in 0..f.Footprint.Depth as usize * rows {
        // SAFETY: the caller's.
        h.update(unsafe { std::slice::from_raw_parts(data.add(f.Offset as usize + row * pitch), row_bytes as usize) });
    }
    let bytes = h.finalize();
    u64::from_le_bytes(bytes.as_bytes()[..8].try_into().expect("eight bytes"))
}

/// The console layout of the description `key` shifted to start at level
/// `first`, as the title shifts it (`desc_rewrite_texture_srv_mip_range`
/// 0x144ECC6C6: the width and the height shifted right by `first`, `first`
/// levels fewer).
fn shifted_layout(key: &[u32; 14], first: u32) -> Option<larp_formats::texture::Layout> {
    let mut k = *key;
    let width = ((u64::from(k[5]) << 32) | u64::from(k[4])) >> (first & 0x3F);
    k[4] = width as u32;
    k[5] = (width >> 32) as u32;
    k[6] >>= first & 0x1F;
    let levels = ((k[7] >> 16) as u16).wrapping_sub(first as u16);
    k[7] = (k[7] & 0xFFFF) | (u32::from(levels) << 16);
    crate::resource::placed_layout(&k)
}

/// Where the layout puts level `level` of slice `slice` in the range's
/// image: `[start, end)`.
fn place(layout: &larp_formats::texture::Layout, level: u32, slice: u32) -> (u64, u64) {
    let m = &layout.mips[level as usize];
    let start = u64::from(slice) * layout.slice_size + m.offset;
    let extent = match m.tail {
        Some(_) => layout.alignment,
        None => u64::from(m.pitch) * u64::from(m.rows) * u64::from(layout.desc.element_bytes),
    };
    (start, start + extent)
}

/// The subresource of `hosted` (of `shape`) that holds title level `level`
/// of slice `slice`, if it holds it.
fn subresource(shape: &Shape, hosted: &Hosted, level: u32, slice: u32) -> Option<u32> {
    let (base, held) = shape.levels();
    if level < held.max(base) {
        return None;
    }
    let d = hosted.desc();
    let mips = u32::from(d.MipLevels).max(1);
    let slices = if d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    (level - base < mips && slice < slices).then_some(slice * mips + level - base)
}

/// The footprint of subresource `sub` of a texture of description `d`, its
/// rows, the bytes of a row with no padding, and its bytes.
fn footprint(d: &D3D12_RESOURCE_DESC, sub: u32) -> Option<(D3D12_PLACED_SUBRESOURCE_FOOTPRINT, u32, u64, u64)> {
    let host = crate::host::host()?;
    let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut row_bytes, mut bytes) = (0u32, 0u64, 0u64);
    // SAFETY: outputs for one subresource.
    unsafe {
        host.device.GetCopyableFootprints(
            d,
            sub,
            1,
            0,
            Some(&mut footprint),
            Some(&mut rows),
            Some(&mut row_bytes),
            Some(&mut bytes),
        );
    }
    (bytes != u64::MAX && bytes > 0).then_some((footprint, rows, row_bytes, bytes))
}

/// The array slices intersecting a partial read. Whole volumes are handled
/// separately because their depth planes form one subresource.
fn read_slices(layout: &larp_formats::texture::Layout, offset: u64, end: u64) -> std::ops::Range<u32> {
    let stride = layout.slice_size;
    if offset >= end || stride == 0 {
        return 0..0;
    }
    let slices = u64::from(layout.slices);
    (offset / stride).min(slices) as u32..end.div_ceil(stride).min(slices) as u32
}

/// `layout` with the complete levels of slice `slice` placed where they
/// lie in a buffer that holds the range's image from `offset`, `len` bytes:
/// one slice of the buffer's size, those levels at their offsets in it (the
/// others at 0, never detiled from it). Its detiling of a level reads the
/// level's bytes where the full layout's would read them in the image.
fn relocated(
    layout: &larp_formats::texture::Layout,
    slice: u32,
    offset: u64,
    len: u64,
) -> larp_formats::texture::Layout {
    let mut r = layout.clone();
    r.slices = 1;
    r.slice_size = len;
    r.size = len;
    for (level, m) in r.mips.iter_mut().enumerate() {
        let (start, end) = place(layout, level as u32, slice);
        m.offset = if start >= offset && end - offset <= len { start - offset } else { 0 };
    }
    r
}

/// Places `footprint` at `total` aligned to [`PLACEMENT`] and returns the new
/// upload end covering both `min_bytes` and `part_slice_bytes`.
fn place_detile_part(
    total: u64,
    footprint: &mut D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    rows: u32,
    min_bytes: u64,
) -> Option<u64> {
    let aligned = total.checked_next_multiple_of(PLACEMENT)?;
    let part_bytes = crate::texture::part_slice_bytes(footprint, rows)?.max(min_bytes);
    let end = aligned.checked_add(part_bytes)?;
    footprint.Offset = aligned;
    Some(end)
}

/// Detiles the levels of `new` whose bytes lie whole in a buffer holding the
/// range's image from `offset` (`bytes`) into upload memory, as uploads into
/// `hosted`, of `shape`. A buffer that holds the whole image is detiled by
/// the layout as it is, whatever its kind (a volume's one level set, read
/// whole). A buffer that holds a part of it is cut by the levels' places,
/// for which the layout's slices must be the title's: one after the other,
/// every level of a slice in it (not 3D, thick or several samples).
///
/// `image`: the layout the range's bytes are in and the title level its
/// level 0 is, where that is not the texture's own ([`Range::shifted`]).
/// The bytes detiled are counted in `count`. With `hashes`, each piece
/// detiled is hashed ([`Detiled::hashes`]).
#[allow(clippy::too_many_arguments)]
fn detile(
    shape: &Shape,
    hosted: &Arc<Hosted>,
    new: (u32, u32),
    offset: u64,
    bytes: &[u8],
    cpu: bool,
    image: Option<&(larp_formats::texture::Layout, u32)>,
    count: usize,
    hashes: bool,
) -> Detiled {
    let _zone = larp_tracy::zone!("mips: detile a read");
    let mut d = Detiled {
        upload: None,
        base: std::ptr::null(),
        done: Vec::new(),
        misplaced: false,
        cpu: Vec::new(),
        hashes: Vec::new(),
    };
    let (layout, shift) = match image {
        Some((layout, shift)) => (layout, *shift),
        None => (shape.layout(), 0),
    };
    let three_d = layout.desc.dimension == larp_formats::texture::Dimension::Tex3d;
    let len = bytes.len() as u64;
    let Some(end) = offset.checked_add(len) else {
        d.misplaced = true;
        return d;
    };
    let whole = offset == 0 && len >= layout.size;
    if !whole && (layout.thick || three_d || layout.desc.samples != 1) {
        d.misplaced = true;
        return d;
    }
    let slices = if three_d { 0..1 } else if whole { 0..layout.slices } else { read_slices(layout, offset, end) };
    let levels = new.0.max(shift)..new.1.min(layout.desc.mips + shift);
    // Keep each slice contiguous, in the same order as the upload copies.
    // Whole reads visit every slice/mip pair, so size this list once. Partial
    // reads can cover only a small subset and keep the incremental path.
    let mut parts: Vec<DetilePart> = if whole {
        Vec::with_capacity(slices.len().saturating_mul(levels.len()))
    } else {
        Vec::new()
    };
    let mut total = 0u64;
    #[cfg(all(windows, feature = "diagnostics"))]
    let try_cached = whole && image.is_none() && !layout.thick && !three_d
        && layout.desc.samples == 1 && crate::texevents::reuse_mip_footprints();
    #[cfg(all(windows, feature = "diagnostics"))]
    let primed = try_cached && shape.prime_mip_footprints(hosted.desc());
    #[cfg(all(windows, feature = "diagnostics"))]
    let cached = try_cached.then(|| shape.cached_mip_footprint_rows(hosted.desc())).flatten();
    #[cfg(all(windows, feature = "diagnostics"))]
    let (mut reused_parts, mut queried_parts) = (0, 0);
    for slice in slices {
        for level in levels.clone() {
            if !whole {
                let (a, b) = place(layout, level - shift, slice);
                if a < offset || b > end {
                    d.misplaced |= a < end && b > offset;
                    continue;
                }
            }
            let Some(sub) = subresource(shape, hosted, level, slice) else {
                d.misplaced = true;
                continue;
            };
            #[cfg(all(windows, feature = "diagnostics"))]
            let planned = cached.as_ref().and_then(|cached| {
                let (f, rows, row_bytes) = cached(sub)?;
                // In the allowlisted ordinary 2D single-plane formats the
                // driver tail fits the full padded slice. Re-place below
                // relative to this mip subset, not the shape's packed offsets.
                let n = crate::texture::part_slice_bytes(&f, rows)?;
                reused_parts += 1;
                Some((f, rows, row_bytes, n))
            }).or_else(|| {
                if try_cached {
                    queried_parts += 1;
                }
                footprint(hosted.desc(), sub)
            });
            #[cfg(not(all(windows, feature = "diagnostics")))]
            let planned = footprint(hosted.desc(), sub);
            let Some((mut f, rows, row_bytes, n)) = planned else {
                d.misplaced = true;
                continue;
            };
            let Some(next_total) = place_detile_part(total, &mut f, rows, n) else {
                d.misplaced = true;
                continue;
            };
            total = next_total;
            parts.push((level, slice, sub, f, rows, row_bytes));
        }
    }
    #[cfg(all(windows, feature = "diagnostics"))]
    if try_cached {
        for (counter, value) in FOOTPRINT_REUSE.iter().zip([u64::from(primed), reused_parts, queried_parts]) {
            if value != 0 {
                counter.fetch_add(value, Relaxed);
            }
        }
    }
    if parts.is_empty() {
        d.misplaced = true;
        return d;
    }
    let Some(cut) = crate::texevents::upload_memory(total) else {
        add(NO_UPLOAD, 1);
        return d;
    };
    reserve_detile_outputs(&mut d, &parts, hashes, cpu);
    let mut copies = Vec::with_capacity(parts.len());
    let mut detile_parts = Vec::with_capacity(levels.len());
    for these in parts.chunk_by(|a, b| a.1 == b.1) {
        let slice = these[0].1;
        // (The title's slice in the layout as it is; the one slice of a
        // relocated one.)
        // Whole reads already use the full layout. Borrow it instead of
        // cloning its mip metadata once per array/cube slice.
        let relocated_layout;
        let (r, in_layout) = if whole {
            (layout, slice)
        } else {
            relocated_layout = relocated(layout, slice, offset, len);
            (&relocated_layout, 0)
        };
        detile_parts.clear();
        detile_parts.extend(these.iter().map(|&(mip, _, _, footprint, rows, _)| {
            crate::texture::Part { mip: mip - shift, slice: in_layout, footprint, rows }
        }));
        if !crate::texture::detile_into(r, bytes, cut.data, &detile_parts) {
            add(NOT_DETILED, 1);
            continue;
        }
        for &(level, slice, sub, f, rows, row_bytes) in these {
            d.done.push((level, slice));
            if hashes {
                // SAFETY: the upload memory holds the footprint, written by
                // the detiling just now.
                let hash = unsafe { piece_hash(cut.data, &f, rows, row_bytes) };
                d.hashes.push(((level, slice), hash));
            }
            add(count, u64::from(f.Footprint.RowPitch) * u64::from(rows) * u64::from(f.Footprint.Depth));
            if cpu && level == 0 {
                let mip = &layout.mips[0];
                // Only the single plane that the CPU layout describes.
                // RowPitch includes upload padding, even for block formats.
                if mip.depth == 1 && f.Footprint.Depth == 1 && mip.height <= rows
                    && let Some(width) = mip.width.checked_mul(layout.desc.element_bytes)
                    && width <= f.Footprint.RowPitch
                {
                    // SAFETY: detile_into just wrote these rows in the live
                    // cut. Its footprint is still relative to cut.data.
                    let image = unsafe { tight_upload(cut.data, &[(sub, f)], mip.height, width) };
                    d.cpu.push((slice, image));
                }
            }
            let mut f = f;
            f.Offset += cut.offset;
            copies.push((sub, f));
        }
    }
    if !copies.is_empty() {
        d.base = cut.data.wrapping_sub(cut.offset as usize).cast_const();
        d.upload = Some(Op::Upload {
            into: hosted.clone(),
            buffer: cut.buffer,
            copies,
            arena: cut.arena,
            pin: cut.pin,
        });
    }
    d
}

/// The plain image of level 0 of `r` (of `shape`'s layout), once each of its
/// slices was detiled.
fn cpu_image_of(r: &mut Record, shape: &Shape) -> Option<CpuImage> {
    let layout = shape.layout();
    if (r.cpu_slices.len() as u32) < layout.slices {
        return None;
    }
    let m = layout.mips.first()?;
    let slices = std::mem::take(&mut r.cpu_slices);
    let extra: usize = slices.values().skip(1).map(Vec::len).sum();
    let mut images = slices.into_values();
    let mut bytes = images.next()?;
    bytes.reserve(extra);
    for image in images {
        bytes.extend_from_slice(&image);
    }
    Some(CpuImage {
        bytes: bytes.into(),
        width: layout.desc.width,
        height: layout.desc.height,
        depth: layout.slices,
        row_bytes: m.width * layout.desc.element_bytes,
        rows: m.height,
    })
}

// A smaller first index requests finer levels. Never publish a hole in
// place of a complete coarser chain. A later change may still cover the
// gap or drop the fine levels, so keep the title's requested target.
fn keep_previous_chain(previous: Option<u32>, first: u32, complete: bool) -> bool {
    !complete && previous.is_some_and(|old| first < old)
}

/// Completes `r`'s changes that are complete, oldest first: each only once
/// the one before it is.
fn advance(store: &mut Store, handle: u64, r: &mut Record) {
    advance_with(store, handle, r, &mut exchange, &SHORT);
}

/// [`advance`], a change's texture shown by `show` ([`exchange`]) and the
/// handles left short of levels counted in `counts` ([`SHORT`]).
fn advance_with(
    store: &mut Store,
    handle: u64,
    r: &mut Record,
    show: &mut impl FnMut(u64, &Record, u32, Arc<Shape>, Arc<Hosted>, Vec<Op>),
    counts: &[AtomicU64; SHORT_COUNTS],
) {
    while r.changes.front().is_some_and(|c| c.issued && c.open == 0) {
        let Some(c) = r.changes.pop_front() else { break };
        let textured = c.shape.is_some() && c.hosted.is_some();
        let (first, brought, again) = (c.first, c.found || c.new.0 < c.new.1, c.again);
        complete(store, handle, r, c, show);
        // (A change with no texture shows nothing, as before it.)
        if textured {
            shortfall(r, first, brought, again, counts);
        }
    }
}

/// The first title level from which the texture `r` shows holds every piece
/// of its levels; none: it shows no such texture (none, one with pieces
/// missing, one the host refused).
fn held_from(r: &Record) -> Option<u32> {
    r.shown.as_ref().filter(|(_, _, hosted)| r.shown_whole && !hosted.unmade()).map(|(first, ..)| *first)
}

/// A change of `r` to the levels from `first` on is complete (`brought`: it
/// was to bring levels, by its reads or from the store; `again`: levels the
/// title counted as held among them): whether the texture shown lacks levels
/// from `first` on is kept for the next change and its turns are counted
/// in `counts` ([`SHORT`]).
fn shortfall(r: &mut Record, first: u32, brought: bool, again: bool, counts: &[AtomicU64; SHORT_COUNTS]) {
    let short = !held_from(r).is_some_and(|held| held <= first);
    match (r.short, short) {
        (false, true) => {
            counts[SHORT_FOUND].fetch_add(1, Relaxed);
            counts[SHORT_NOW].fetch_add(1, Relaxed);
        }
        (true, false) => {
            counts[if brought { SHORT_FILLED } else { SHORT_DROPPED }].fetch_add(1, Relaxed);
            counts[SHORT_NOW].fetch_sub(1, Relaxed);
        }
        _ => {}
    }
    if !short {
        r.again_failed = 0;
    } else if again {
        r.again_failed = r.again_failed.saturating_add(1);
        counts[SHORT_AGAIN_FAILED].fetch_add(1, Relaxed);
    }
    r.short = short;
}

/// Upper bound for the old/new subresource pairs copied when replacing a
/// complete mip grid. Partial grids stay incremental to avoid sparse reserves.
fn copy_subresource_capacity(whole: bool, levels: usize, slices: u32) -> usize {
    if whole {
        levels.checked_mul(slices as usize).unwrap_or(0)
    } else {
        0
    }
}

/// The change `c` of `handle` is complete: the levels it keeps are copied on
/// the card from the texture the handle shows into its own, which the
/// handle shows from now on, and the drain makes the slots showing the
/// handle again after those copies. Its texture enters the store if it
/// holds every piece of its levels; the texture shown before is let go
/// ([`Store::release`]). A change found in the store shows its texture with
/// no copy (module comment, "Kept textures": the order).
fn complete(
    store: &mut Store,
    handle: u64,
    r: &mut Record,
    c: Change,
    show: &mut impl FnMut(u64, &Record, u32, Arc<Shape>, Arc<Hosted>, Vec<Op>),
) {
    let (Some(shape), Some(hosted)) = (c.shape, c.hosted) else { return };
    // A replacement known refused cannot provide any levels. Keep a
    // previously whole, not-known-refused chain (including a coarser one
    // or a superset on a drop). If this was a pending Store hit, release
    // the change's one user without releasing the old shown user's hold.
    if hosted.unmade() && held_from(r).is_some() {
        if c.found && let Some(name) = c.name {
            store.release(name, &hosted);
        }
        store.deferred.push(hosted);
        return;
    }
    if c.found {
        let Some(name) = c.name else { return };
        // The texture it shows already: the change's hold is let go.
        if r.shown.as_ref().is_some_and(|(_, _, h)| Arc::ptr_eq(h, &hosted)) {
            store.release(name, &hosted);
            return;
        }
        show(handle, r, c.first, shape.clone(), hosted.clone(), Vec::new());
        if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
            store.release(old_name, old);
        }
        r.shown = Some((c.first, shape, hosted));
        (r.shown_name, r.shown_whole, r.shown_hashes) = (Some(name), true, c.found_hashes);
        return;
    }
    let layout = shape.layout();
    let (levels, slices) = piece_bounds(layout, c.new);
    let missing = c.done.missing(levels, slices);
    if missing > 0 {
        premise(PLACE, || {
            format!(
                "handle {handle:#x}: {missing} of the (level, slice) pieces of levels {}..{} it brings were in no read \
                 whole: not uploaded",
                c.new.0, c.new.1
            )
        });
    }
    // The levels it holds already, with nothing brought: no change.
    if c.new.0 == c.new.1 && r.shown.as_ref().is_some_and(|(first, ..)| *first == c.first) {
        return;
    }
    // The host can refuse a texture after this change completed. A drop
    // cannot replace the last texture the registry still shows with an empty one.
    if c.new.0 == c.new.1
        && r.shown
            .as_ref()
            .is_some_and(|(_, _, old)| old.unmade())
    {
        store.deferred.push(hosted);
        return;
    }
    // A drop to levels the whole texture shown never got (the growths to
    // them failed): there is nothing to copy them from, and it stays.
    if c.new.0 == c.new.1 && held_from(r).is_some_and(|held| c.first < held) {
        store.deferred.push(hosted);
        return;
    }
    // Whether it will hold every piece of its levels, and their hashes.
    let mut whole = missing == 0;
    let mut hashes = c.hashes;
    let mut ops = Vec::new();
    let kept: Vec<u32> = (c.first..layout.desc.mips).filter(|l| !(c.new.0..c.new.1).contains(l)).collect();
    if !kept.is_empty() {
        match &r.shown {
            Some((_, old_shape, old)) => {
                // (One the host refused has no level to copy.)
                whole &= r.shown_whole && !old.unmade();
                let copy_levels = if whole {
                    kept.iter()
                        .filter(|&&level| {
                            subresource(old_shape, old, level, 0).is_some()
                                && subresource(&shape, &hosted, level, 0).is_some()
                        })
                        .count()
                } else {
                    0
                };
                let copy_slices = slices.min(old_shape.layout().slices);
                let mut subresources = CopySubresources::with_capacity(copy_subresource_capacity(
                    whole,
                    copy_levels,
                    copy_slices,
                ));
                let mut lacking = 0;
                for &level in &kept {
                    for slice in 0..slices {
                        match (subresource(old_shape, old, level, slice), subresource(&shape, &hosted, level, slice)) {
                            (Some(from), Some(to)) => {
                                subresources.push((from, to));
                                if let Some(&h) = r.shown_hashes.as_ref().and_then(|h| h.get(&(level, slice))) {
                                    hashes.insert((level, slice), h);
                                }
                            }
                            _ => lacking += 1,
                        }
                    }
                }
                if lacking > 0 {
                    whole = false;
                    premise(PLACE, || format!("handle {handle:#x}: {lacking} pieces of the levels it keeps are not in its texture"));
                }
                // (Nor does the drain get a copy from it to make: it would
                // refuse this texture too, and every later one, where the
                // levels are not asked for again.)
                if !subresources.is_empty() && !old.unmade() {
                    ops.push(Op::Copy { from: old.clone(), into: hosted.clone(), subresources });
                }
            }
            None => {
                whole = false;
                premise(PLACE, || {
                    format!("handle {handle:#x} keeps levels {kept:?} it never held (its first change brought none): not uploaded")
                });
            }
        }
    }
    // A growth opened while the texture before it was still good, which the host
    // refused since: the levels it keeps are nowhere. An older texture the
    // handle still shows stays, not one with holes; the next growth asks for
    // every level ([`brought_to`]). (`shown_whole`: [`refused`] comes yet.)
    let kept_nowhere = !whole
        && r.shown.as_ref().is_some_and(|(_, _, old)| {
            old.unmade() && (r.shown_whole || c.base_refused) && crate::texevents::handle_keeps(handle, old)
        });
    // (Nor does a texture the host has refused by now take its place.)
    if kept_nowhere || keep_previous_chain(held_from(r), c.first, whole && !hosted.unmade()) {
        // The upload queue owns its references. Release our last hold
        // outside MIPS just as the store does for an evicted texture.
        store.deferred.push(hosted);
        return;
    }
    show(handle, r, c.first, shape.clone(), hosted.clone(), ops);
    let hashes = kept_check().then(|| Arc::new(hashes));
    let indexed = match c.name {
        Some(name) if whole => store.enter(name, r.key, &hosted, hashes.clone()).then_some(name),
        _ => None,
    };
    if let (Some(old_name), Some((_, _, old))) = (r.shown_name, &r.shown) {
        store.release(old_name, old);
    }
    r.shown = Some((c.first, shape, hosted));
    (r.shown_name, r.shown_whole, r.shown_hashes) = (indexed, whole, hashes);
}

/// `hosted` (of `shape`, from title level `first`) is `handle`'s texture
/// from now on, after `ops`: the registry's entry and the ops under the
/// queue's lock, so a drain takes both or neither (its making of the
/// handle's slots finds the new entry). A texture no drain has sent waits
/// behind the handle's entry until the drain that takes these ops has
/// sent them (`crate::texevents::handle_shows`, `handle_sent`): that drain
/// finds it waiting, as the registry has it before the ops are queued.
fn exchange(handle: u64, r: &Record, first: u32, shape: Arc<Shape>, hosted: Arc<Hosted>, mut ops: Vec<Op>) {
    ops.push(Op::Shows { handle, hosted: hosted.clone() });
    add(EXCHANGED, 1);
    let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
    crate::texevents::handle_shows(handle, r.key, first, shape, hosted);
    put(&mut queued, ops);
}

/// A plain image of a texture's level ([`cpu_image`]: level 0;
/// [`level_image`]: the level asked for): tight rows (of blocks for a
/// block-compressed format), slices in order.
#[derive(Clone, Debug)]
pub struct CpuImage {
    pub bytes: std::sync::Arc<[u8]>,
    /// The level's width and height in texels, and its depth (a volume's)
    /// or slices.
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// The bytes of one row (of blocks) in `bytes`, and the rows of a slice.
    pub row_bytes: u32,
    pub rows: u32,
}

/// The plain image of level 0 kept for a handle handed out with
/// [`Range::cpu_read`]; none while level 0 has not been detiled for it.
pub fn cpu_image(handle: u64) -> Option<CpuImage> {
    with_mips(|m| match mip_record(m, handle) {
        Ok(r) => r.cpu_image.clone(),
        Err(kind) => {
            premise(kind, || format!("cpu_image({handle:#x})"));
            None
        }
    })
}

// ---------------------------------------------------------------------------
// Kept textures (module comment).

/// Fallback for untracked pieces. Frames until the allocator is assumed
/// to count the drop as free. A slot can keep the texture for up to
/// `crate::texevents`' two frames of linger, and its memory goes when the
/// submissions running at the drop have finished (`crate::host::retire`).
const GOING_FRAMES: u64 = 3;

/// Non-pooled retirements remain credited until both their submission and
/// grace frames have passed. Adjacent drops with the same two expiry keys
/// can share a record, without changing deferred texture ownership or
/// per-drop accounting. Saturating byte addition gives the same result
/// when subtracting credits from any u64 deficit.
fn push_going(going: &mut VecDeque<(u64, u64, u64)>, started: u64, at: u64, bytes: u64) {
    if let Some(last) = going.back_mut().filter(|last| last.0 == started && last.1 == at) {
        last.2 = last.2.saturating_add(bytes);
    } else {
        going.push_back((started, at, bytes));
    }
}

fn expire_going(going: &mut VecDeque<(u64, u64, u64)>, finished: u64, frame: u64) {
    going.retain(|&(started, at, _)| finished < started || frame < at + GOING_FRAMES);
}

fn credit_going(going: &VecDeque<(u64, u64, u64)>, asked: u64) -> u64 {
    going.iter().fold(asked, |left, g| left.saturating_sub(g.2))
}

mod again;
mod by_need;
mod maintenance;
mod relocate;

/// Runs one bounded live-compaction step on sparse streamed texture heaps
/// before `take()` drains queued copy/show operations.
pub(crate) fn relocate(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) {
    relocate::step(device);
}

/// The operations the mip store needs from a hosted texture. Monomorphized
/// for the production `Arc<Hosted>` and deterministic store tests.
trait StoreTexture: Clone {
    fn same(&self, other: &Self) -> bool;
    fn unmade(&self) -> bool;
    fn bytes(&self) -> Option<u64>;
    fn complete_for_reclaim(&self, finished: u64) -> bool;
    fn placement(&self) -> Option<&crate::texheap::Placement>;

    fn leaving(&self) -> bool {
        self.placement().is_some_and(crate::texheap::Placement::leaving)
    }
}

impl StoreTexture for Arc<Hosted> {
    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(self, other)
    }

    fn unmade(&self) -> bool {
        self.as_ref().unmade()
    }

    /// (None too for one made and then refused: it is no use to anyone, so the
    /// store does not keep it, nor drop a coarser one for it.)
    fn bytes(&self) -> Option<u64> {
        if self.as_ref().unmade() { None } else { self.as_ref().bytes() }
    }

    fn complete_for_reclaim(&self, finished: u64) -> bool {
        self.as_ref().completed_mip_chain(finished) && StoreTexture::bytes(self).is_some()
    }

    fn placement(&self) -> Option<&crate::texheap::Placement> {
        self.as_ref().placement()
    }
}

/// A texture of the store.
struct Stored<T = Arc<Hosted>> {
    hosted: T,
    /// The description it is of: a name found with another is not taken.
    key: [u32; 14],
    /// The handles that show it and the open changes that took it; none:
    /// kept, at `since` in [`Store::kept`], of `bytes`.
    users: u32,
    since: u64,
    bytes: u64,
    /// The look ([`Store::looks`]) by which its memory was there: the later ones
    /// count its bytes. Zero once they came off the ceiling ([`Store::take_off`]);
    /// [`UNSEEN`] until a look finds the memory made.
    seen: u64,
    /// With [`kept_check`]: its pieces' hashes.
    hashes: Option<Arc<Hashes>>,
}

/// [`Stored::seen`] of a texture that entered the store before its memory was made.
const UNSEEN: u64 = u64::MAX;

/// The first few variants of one source fit in its index entry without
/// allocating under MIPS. Larger sets spill to the existing vector path.
const CONTENT_LEVELS_INLINE: usize = 4;
type ContentLevels = smallvec::SmallVec<[u32; CONTENT_LEVELS_INLINE]>;

/// First mip levels present in [`Store`], indexed by source `(path, index)`.
/// Lookups scan only the few mip variants retained for that source texture.
#[derive(Default)]
struct ContentIndex(HashMap<(u32, u32), ContentLevels>);

impl ContentIndex {
    fn insert(&mut self, name: Name) {
        let levels = self.0.entry((name.path, name.index)).or_default();
        if !levels.contains(&name.first) {
            levels.push(name.first);
        }
    }

    fn remove(&mut self, name: Name) {
        if let Some(levels) = self.0.get_mut(&(name.path, name.index)) {
            levels.retain(|f| *f != name.first);
            if levels.is_empty() {
                self.0.remove(&(name.path, name.index));
            }
        }
    }

    /// The first levels of `name`'s source in the index finer than its own.
    fn finer(&self, name: Name) -> impl Iterator<Item = u32> + '_ {
        self.0
            .get(&(name.path, name.index))
            .into_iter()
            .flat_map(|levels| levels.iter())
            .copied()
            .filter(move |&f| f < name.first)
    }

    #[cfg(test)]
    fn has_finer(&self, name: Name) -> bool {
        self.finer(name).next().is_some()
    }
}

/// Every complete mip texture on the card by its name (module comment,
/// "Kept textures"). Under the handles' lock.
struct Store<T = Arc<Hosted>> {
    by_name: HashMap<Name, Stored<T>>,
    by_content: ContentIndex,
    /// Keep removed textures alive until `with_locked_mips` releases MIPS.
    deferred: Vec<T>,
    /// The kept side, least recently kept first: by when, the name.
    kept: BTreeMap<u64, Name>,
    tick: u64,
    kept_bytes: u64,
    sweep: maintenance::Sweep,
    cold_residency: maintenance::ColdResidency,
    /// WDDM residency priority ops queued under `MIPS` and applied strictly
    /// after `MIPS` drops in [`with_locked_mips`].
    pending_residency: Vec<crate::texheap::ResidencyOp>,
    /// Fallback for non-pooled drops. Pooled pieces are counted by the
    /// allocator through actual destruction, never in both places.
    going: VecDeque<(u64, u64, u64)>,
    /// The frame of the last look at the card's memory ([`Store::trim`]).
    looked: Option<u64>,
    /// The count from [`crate::cardmem::room`] that supplied this limit.
    card_look: u64,
    /// The kept-side ceiling at that look (zero without a budget or override),
    /// at the system's commit pressure then ([`kept_limit_under`]).
    limit: u64,
    /// The same ceiling at no commit pressure ([`kept_limit`]): what a rise
    /// of the pressure before the next look holds the kept side to
    /// ([`Store::trim_for_commit_pressure`]).
    ceiling: u64,
    /// The commit pressure `limit` was last set at.
    pressure: crate::commit_pressure::CommitPressure,
    /// Bytes still needed from later releases to satisfy that look's reserve.
    pressure_need: u64,
    /// Whether the higher automatic ceiling is still active.
    high_tier: bool,
    /// Last system reading from a submission, shared with releases under MIPS.
    headroom: Option<MemoryHeadroom>,
    /// With [`by_need::on`]: what the ceiling by need goes by.
    need: Option<by_need::Need>,
    /// Whether `ceiling` is one by need, and the last look asked for no reserve.
    by_need: bool,
    /// With `by_need`: the bytes the textures shown still are past the room that
    /// leaves the kept side anything. While it is not zero, `ceiling` is.
    short: u64,
    /// The looks at the card so far.
    looks: u64,
    /// With [`by_need::on`], from the first look on: the names in the store whose
    /// memory no look has found made yet ([`Store::see_made`]).
    unseen: Option<Vec<Name>>,
    /// The names dropped last, to count those asked for again.
    dropped: again::Dropped,
}

impl<T> Default for Store<T> {
    fn default() -> Self {
        Self {
            by_name: HashMap::new(),
            by_content: ContentIndex::default(),
            deferred: Vec::new(),
            kept: BTreeMap::new(),
            tick: 0,
            kept_bytes: 0,
            sweep: maintenance::Sweep::default(),
            cold_residency: maintenance::ColdResidency::default(),
            pending_residency: Vec::new(),
            going: VecDeque::new(),
            looked: None,
            card_look: 0,
            limit: 0,
            ceiling: 0,
            pressure: crate::commit_pressure::CommitPressure::Normal,
            pressure_need: 0,
            high_tier: false,
            headroom: None,
            need: None,
            by_need: false,
            short: 0,
            looks: 0,
            unseen: None,
            dropped: again::Dropped::default(),
        }
    }
}

impl<T: StoreTexture> Store<T> {
    fn insert_entry(&mut self, name: Name, stored: Stored<T>) {
        if let Some(replaced) = self.by_name.insert(name, stored) {
            self.deferred.push(replaced.hosted);
        }
        self.by_content.insert(name);
    }

    fn remove_entry(&mut self, name: Name) -> Option<Stored<T>> {
        let removed = self.by_name.remove(&name)?;
        self.by_content.remove(name);
        Some(removed)
    }

    /// A finer set of `name`'s source in the store that a handle of
    /// description `key` could be given ([`Store::find`]): completed first
    /// copy and of that description. Allocation or a partial drain alone
    /// cannot safely replace a kept coarser set.
    fn has_usable_finer(&self, name: Name, key: &[u32; 14]) -> bool {
        let finished = crate::host::finished();
        self.by_content.finer(name).any(|first| {
            self.by_name
                .get(&Name { first, ..name })
                .is_some_and(|s| s.key == *key && s.hosted.complete_for_reclaim(finished))
        })
    }

    /// With a ceiling by need: `bytes` of the kept side are shown again. What the
    /// shown textures take comes off what the last look left the kept side, and
    /// what that does not hold they are short of.
    fn take_off(&mut self, bytes: u64) {
        let held = bytes.min(self.ceiling);
        self.ceiling -= held;
        self.short = self.short.saturating_add(bytes - held);
        self.limit = kept_limit_under(self.ceiling, self.pressure);
    }

    /// With a ceiling by need: `bytes` counted among the shown textures, by the
    /// last look or by [`Store::take_off`], are the kept side's now, past what the
    /// shown ones are short of.
    fn give_back(&mut self, bytes: u64) {
        let paid = bytes.min(self.short);
        self.short -= paid;
        self.ceiling = self.ceiling.saturating_add(bytes - paid);
        self.limit = kept_limit_under(self.ceiling, self.pressure);
    }

    /// Notes the textures whose memory was made since they entered. This look
    /// may have read the heaps before that; the next one counts them. The first
    /// look by need goes through the store for those that entered before it.
    fn see_made(&mut self) {
        if self.need.is_none() {
            return;
        }
        let (by_name, look) = (&mut self.by_name, self.looks);
        let unseen = self.unseen.get_or_insert_with(|| {
            by_name.iter().filter(|(_, s)| s.seen == UNSEEN).map(|(name, _)| *name).collect()
        });
        unseen.retain(|name| {
            let Some(s) = by_name.get_mut(name).filter(|s| s.seen == UNSEEN) else { return false };
            if s.hosted.bytes().is_some() {
                s.seen = look;
            }
            // (One the host had no memory for never has bytes.)
            s.seen == UNSEEN && !s.hosted.unmade()
        });
    }

    /// Whether the kept side is at its ceiling with `adding` more bytes, or
    /// the card was short of room at the last look ([`drop_reason`]). Only
    /// then does a coarser kept set make way for a finer one of its source:
    /// with room to spare it stays, for a re-stream that starts coarse.
    fn short_of_room(&self, adding: u64) -> bool {
        drop_reason(self.limit, self.kept_bytes.saturating_add(adding), None).is_some() || self.pressure_need > 0
    }

    /// Drops older coarser kept entries (`entry.first > name.first`) for the
    /// same `(path, index)` when a finer level set is inserted or kept, if
    /// the finer one's first complete copy has finished, the coarser ones are
    /// of its description, and the store is short of room ([`Store::short_of_room`]).
    /// Retaining the index in place avoids allocating a temporary name list.
    fn drop_coarser_kept(&mut self, name: Name, frame: u64) {
        if !self.short_of_room(0) {
            return;
        }
        let finished = crate::host::finished();
        let Some(finer_key) = self.by_name.get(&name).filter(|s| s.hosted.complete_for_reclaim(finished)).map(|s| s.key)
        else {
            return;
        };
        let key = (name.path, name.index);
        let mut empty = false;
        if let Some(levels) = self.by_content.0.get_mut(&key) {
            levels.retain(|level| {
                let first = *level;
                if first <= name.first {
                    return true;
                }
                let candidate = Name { path: name.path, index: name.index, first };
                let stored = self.by_name.get(&candidate);
                // Every change to `by_name` goes through `insert_entry` and
                // `remove_entry`; release builds still drop a stale level.
                debug_assert!(stored.is_some(), "{candidate:?} is in the content index but not in the store");
                let Some(stored) = stored else { return false };
                if stored.users > 0 || stored.key != finer_key {
                    return true;
                }
                if let Some(removed) = self.by_name.remove(&candidate) {
                    self.kept.remove(&removed.since);
                    self.kept_bytes = self.kept_bytes.saturating_sub(removed.bytes);
                    if !removed.hosted.leaving() {
                        push_going(&mut self.going, crate::host::started(), frame, removed.bytes);
                    }
                    self.deferred.push(removed.hosted);
                    add(COARSER_RETIRED, 1);
                }
                false
            });
            empty = levels.is_empty();
        }
        if empty {
            self.by_content.0.remove(&key);
        }
    }
    /// The texture of `name` for a change of a handle of description `key`
    /// (texinfo `texinfo`, for the premise), now one of its users, with its
    /// hashes; none: not on the card (counted).
    fn find(&mut self, name: Name, key: &[u32; 14], texinfo: usize) -> Option<(T, Option<Arc<Hashes>>)> {
        let Some(s) = self.by_name.get_mut(&name) else {
            add(NOT_FOUND, 1);
            if !self.dropped.is_empty()
                && let Some(drop) = self.dropped.asked(name, crate::host::now_ms())
            {
                crate::cardmem::kept_asked_again(drop.why);
                #[cfg(feature = "diagnostics")]
                crate::cardmem::kept_asked_again_bytes(drop.why, drop.bytes);
            }
            return None;
        };
        if s.key != *key {
            let other = s.key;
            premise(KEPT_OTHER_DESC, || {
                format!("{name:?} (texinfo {texinfo:#x}) asked for with description {key:x?}; the store's is of {other:x?}")
            });
            add(NOT_FOUND, 1);
            return None;
        }
        if s.hosted.unmade() {
            add(NOT_FOUND, 1);
            return None;
        }
        let mut shown_again = 0;
        if s.users == 0 {
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            if self.by_need {
                s.seen = 0;
                shown_again = s.bytes;
            }
            if let Some(p) = s.hosted.placement() {
                let (pool, heap, generation) = (p.pool(), p.heap(), p.generation());
                if !self.cold_residency.cold_heaps.is_empty()
                    && self.cold_residency.cold_heaps.remove(&(pool, heap, generation))
                    && let Some(op) = crate::texheap::mark_warm(pool, heap, generation)
                {
                    self.pending_residency.push(op);
                }
            }
            add(FROM_KEPT, 1);
        } else {
            add(FROM_SHOWN, 1);
        }
        s.users += 1;
        let found = (s.hosted.clone(), s.hashes.clone());
        if shown_again > 0 {
            self.take_off(shown_again);
        }
        Some(found)
    }

    /// `hosted`, a complete texture of `name` that a handle shows from now
    /// on, made by a change that was not found: the store's, with that
    /// handle its user, unless a texture of the name has users already (it
    /// was read again while another was on its way: shown, not indexed). A
    /// kept one of the name is dropped for it.
    fn enter(&mut self, name: Name, key: [u32; 14], hosted: &T, hashes: Option<Arc<Hashes>>) -> bool {
        self.enter_at(name, key, hosted, hashes, crate::frame::current())
    }

    fn enter_at(
        &mut self,
        name: Name,
        key: [u32; 14],
        hosted: &T,
        hashes: Option<Arc<Hashes>>,
        frame: u64,
    ) -> bool {
        if let Some(s) = self.by_name.get(&name) {
            if s.users > 0 {
                add(NOT_INDEXED, 1);
                return false;
            }
            self.kept.remove(&s.since);
            self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
            add(SUPERSEDED, 1);
        }
        // (Not [`StoreTexture::unmade`]: that one is false while the memory is yet to be made.)
        let seen = if hosted.bytes().is_none() { UNSEEN } else { self.looks };
        if seen == UNSEEN && let Some(unseen) = &mut self.unseen {
            unseen.push(name);
        }
        self.insert_entry(name, Stored { hosted: hosted.clone(), key, users: 1, since: 0, bytes: 0, seen, hashes });
        self.drop_coarser_kept(name, frame);
        true
    }

    /// One user of `name`'s texture `hosted` lets it go (a handle released,
    /// another texture shown in its place, a found change discarded). With
    /// none left it is kept, if the host made it (and, when the store is
    /// short of room, no usable finer mip set of the same texture is in it);
    /// else it leaves the store.
    fn release(&mut self, name: Name, hosted: &T) {
        self.release_at(name, hosted, crate::frame::current(), |store| store.trim());
    }

    fn release_at(
        &mut self,
        name: Name,
        hosted: &T,
        frame: u64,
        trim: impl FnOnce(&mut Self),
    ) {
        let (bytes, key, seen) = {
            let Some(s) = self.by_name.get_mut(&name).filter(|s| s.hosted.same(hosted)) else { return };
            s.users = s.users.saturating_sub(1);
            if s.users > 0 {
                return;
            }
            (s.hosted.bytes(), s.key, s.seen)
        };
        let Some(bytes) = bytes else {
            if let Some(removed) = self.remove_entry(name) {
                self.deferred.push(removed.hosted);
            }
            return;
        };
        if self.by_need && seen < self.looks {
            self.give_back(bytes);
        }
        if self.short_of_room(bytes) && self.has_usable_finer(name, &key) {
            if let Some(removed) = self.remove_entry(name) {
                if !removed.hosted.leaving() {
                    push_going(&mut self.going, crate::host::started(), frame, bytes);
                }
                self.deferred.push(removed.hosted);
                add(COARSER_RETIRED, 1);
            }
            return;
        }
        self.tick += 1;
        if let Some(s) = self.by_name.get_mut(&name) {
            (s.since, s.bytes) = (self.tick, bytes);
        }
        self.kept.insert(self.tick, name);
        self.kept_bytes += bytes;
        add(KEPT_ENTERED, 1);
        self.drop_coarser_kept(name, frame);
        trim(self);
    }

    fn update_headroom(&mut self, sample: Option<MemoryHeadroom>) {
        self.headroom = sample;
        // A release may already have checked the budget this frame.
        self.looked = None;
        self.pressure_need = 0;
    }

    /// Drops kept textures, least recently kept first, until the host
    /// textures' heaps have the free space the card's budget asks for
    /// (module comment, "The limit"; the bytes dropped whose textures may
    /// not have gone yet count as free). With no budget reported, only an
    /// explicit cap keeps anything. The ceiling is checked every time a
    /// texture is kept because a frame can release tens of textures.
    fn trim(&mut self) {
        let frame = crate::frame::current();
        if by_need::on() && self.looked != Some(frame) {
            self.need.get_or_insert_default().reading = by_need::Reading::now();
        }
        let budget = || {
            let _zone = larp_tracy::zone_fine!("mips: check card memory budget");
            let (figures, look) = crate::cardmem::figures_with_room_look();
            (figures, kept_cap(), look)
        };
        let heap_bytes = || {
            let _zone = larp_tracy::zone_fine!("mips: check texture heap usage");
            crate::texheap::sweep_bytes()
        };
        self.trim_with_pressure(
            frame,
            crate::commit_pressure::current(),
            budget,
            crate::host::finished,
            heap_bytes,
            |store, why| store.drop_oldest(frame, why),
        );
    }

    #[cfg(test)]
    fn trim_with(
        &mut self,
        frame: u64,
        budget: impl FnOnce() -> (Option<crate::cardmem::Figures>, Option<u64>, u64),
        finished: impl FnOnce() -> u64,
        heap_bytes: impl FnOnce() -> Option<[u64; 2]>,
        drop_oldest: impl FnMut(&mut Self, crate::cardmem::KeptDrop) -> Option<u64>,
    ) {
        self.trim_with_pressure(
            frame,
            crate::commit_pressure::CommitPressure::Normal,
            budget,
            finished,
            heap_bytes,
            drop_oldest,
        );
    }

    fn trim_with_pressure(
        &mut self,
        frame: u64,
        pressure: crate::commit_pressure::CommitPressure,
        budget: impl FnOnce() -> (Option<crate::cardmem::Figures>, Option<u64>, u64),
        finished: impl FnOnce() -> u64,
        heap_bytes: impl FnOnce() -> Option<[u64; 2]>,
        mut drop_oldest: impl FnMut(&mut Self, crate::cardmem::KeptDrop) -> Option<u64>,
    ) {
        if self.looked == Some(frame) {
            if !self.kept.is_empty() {
                self.trim_to_limit(&mut drop_oldest);
                if self.pressure_need > 0 {
                    // The last look already credited all free and pending bytes.
                    self.trim_for_pressure(Room { free: 0, asked: self.pressure_need }, drop_oldest);
                }
            }
            return;
        }
        // Even an empty submission must cache the ceiling and any deficit
        // so later releases don't have to query the card on a worker.
        let (figures, cap, look) = budget();
        self.card_look = look;
        (self.ceiling, self.high_tier) =
            kept_limit(figures.map(|f| f.target()), self.headroom, self.high_tier, cap);
        self.limit = kept_limit_under(self.ceiling, pressure);
        self.pressure = pressure;
        self.looked = Some(frame);
        self.looks += 1;
        self.see_made();
        self.pressure_need = 0;
        // With a zero ceiling every release adds a drop and leaves kept empty.
        if !self.going.is_empty() {
            let finished = finished();
            expire_going(&mut self.going, finished, frame);
        }
        // An explicit cap wins.
        let by_need = match (&mut self.need, figures, cap) {
            (Some(need), Some(f), None) => {
                let going = self.going.iter().fold(0u64, |sum, g| sum.saturating_add(g.2));
                need.ceiling(frame, f, self.kept_bytes, going)
            }
            _ => None,
        };
        self.by_need = by_need.is_some();
        self.short = 0;
        if let Some((ceiling, short)) = by_need {
            (self.ceiling, self.short) = (ceiling, short);
            self.limit = kept_limit_under(ceiling, pressure);
        }
        let had_kept = !self.kept.is_empty();
        if had_kept {
            self.trim_to_limit(&mut drop_oldest);
        }
        self.maintain_cold_residency(frame, figures);
        let Some(f) = figures else {
            if had_kept {
                premise(KEPT_NO_BUDGET, || {
                    "the system reports no budget for the card's memory: nothing is kept, or up to LARP_KEPT_MIPS_MB if set"
                        .into()
                });
            }
            return;
        };
        if self.by_need {
            // The ceiling left the next textures their room.
            return;
        }
        let asked = f.used.saturating_add(f.reserve()).saturating_sub(f.target());
        if asked == 0 {
            return;
        }
        // Snapshot before the block pass. Each new drop is credited once
        // here, even if its whole heap disappears before the next DXGI look.
        let [heaps, taken] = heap_bytes().unwrap_or_default();
        let asked = credit_going(&self.going, asked);
        let dropped = self.compact(frame, f);
        let free = heaps.saturating_sub(taken).saturating_add(dropped);
        self.trim_for_pressure(Room { free, asked }, drop_oldest);
    }

    /// Holds the kept side at once to the last look's ceiling at the
    /// commit `pressure` now ([`kept_limit_under`]), with no new look at the
    /// card: [`Store::trim`] looks once a frame and would keep the limit of
    /// its look until the next. Never raises the limit; the next look sets
    /// it anew. Lowered with nothing kept too: a texture kept later in this
    /// frame is held to it. A texture dropped leaves as at any trim
    /// ([`Store::drop_oldest`]), reducing any cached card-pressure deficit too.
    fn trim_for_commit_pressure(&mut self, pressure: crate::commit_pressure::CommitPressure, frame: u64) {
        self.limit = self.limit.min(kept_limit_under(self.ceiling, pressure));
        self.pressure = self.pressure.max(pressure);
        if !self.kept.is_empty() {
            self.trim_to_limit(|store, why| store.drop_oldest(frame, why));
        }
    }

    fn trim_to_limit(&mut self, mut drop_oldest: impl FnMut(&mut Self, crate::cardmem::KeptDrop) -> Option<u64>) {
        while let Some(why) = drop_reason(self.limit, self.kept_bytes, None) {
            // A ceiling by need is what the target leaves; lowered from that, it is commit pressure's.
            let why = if self.by_need && self.pressure == crate::commit_pressure::CommitPressure::Normal { crate::cardmem::KeptDrop::Target } else { why };
            let Some(bytes) = drop_oldest(self, why) else { break };
            // A fresh look counts pending drops in the pools or going. Between looks
            // they reduce the cached deficit directly.
            self.pressure_need = self.pressure_need.saturating_sub(bytes);
        }
    }

    fn trim_for_pressure(
        &mut self,
        mut room: Room,
        mut drop_oldest: impl FnMut(&mut Self, crate::cardmem::KeptDrop) -> Option<u64>,
    ) {
        while !self.kept.is_empty() {
            let Some(why) = drop_reason(self.limit, self.kept_bytes, Some(room)) else { break };
            let Some(bytes) = drop_oldest(self, why) else { break };
            room.free = room.free.saturating_add(bytes);
        }
        self.pressure_need = room.asked.saturating_sub(room.free);
    }

    /// The least recently kept texture leaves the store (counted, for
    /// `why`): its bytes, none with nothing kept.
    fn drop_oldest(&mut self, frame: u64, why: crate::cardmem::KeptDrop) -> Option<u64> {
        let (&since, _) = self.kept.first_key_value()?;
        self.drop_kept(frame, since, why)
    }

    fn drop_kept(&mut self, frame: u64, since: u64, why: crate::cardmem::KeptDrop) -> Option<u64> {
        let name = self.kept.remove(&since)?;
        let s = self.remove_entry(name)?;
        self.kept_bytes = self.kept_bytes.saturating_sub(s.bytes);
        if !s.hosted.leaving() {
            push_going(&mut self.going, crate::host::started(), frame, s.bytes);
        }
        add(DROPPED, 1);
        add(DROPPED_BYTES, s.bytes);
        crate::cardmem::kept_dropped(why, s.bytes);
        self.dropped.note(
            name,
            again::Asked {
                why,
                #[cfg(feature = "diagnostics")]
                bytes: s.bytes,
            },
            crate::host::now_ms(),
        );
        self.deferred.push(s.hosted);
        Some(s.bytes)
    }
}

/// The heaps' room at a look at the card ([`Store::trim`]): their free
/// bytes (with those dropped that may not have gone yet) and the free bytes
/// the card's target asks for.
#[derive(Clone, Copy)]
struct Room {
    free: u64,
    asked: u64,
}

/// Why the least recently kept texture leaves the store now, with the
/// kept side's ceiling `limit` (zero: nothing is kept) and `kept` bytes
/// kept, and the heaps' `room` at a look at the card; none: it stays. The
/// ceiling is checked first, then any shortfall from the last look.
fn drop_reason(limit: u64, kept: u64, room: Option<Room>) -> Option<crate::cardmem::KeptDrop> {
    use crate::cardmem::KeptDrop;
    if limit == 0 || kept > limit {
        return Some(KeptDrop::Ceiling);
    }
    room.filter(|r| r.free < r.asked).map(|_| KeptDrop::Target)
}

const MIN_RAM: u64 = 30 << 30;

// Only Windows supplies host readings outside tests.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy)]
struct MemoryHeadroom {
    total_ram: u64,
    avail_ram: u64,
    commit_headroom: Option<u64>,
}

#[cfg(any(windows, test))]
fn claim_headroom_sample(next: &AtomicU64, now_ms: u64) -> bool {
    const INTERVAL_MS: u64 = 250;
    // The deadline only elects a sampler. MIPS publishes the reading.
    let due = next.load(Relaxed);
    now_ms >= due && next.compare_exchange(due, now_ms + INTERVAL_MS, Relaxed, Relaxed).is_ok()
}

/// Before taking MIPS, skip an unchanged interval (None) or return a new
/// reading, including a failed query (Some(None)) that revokes the higher tier.
#[cfg(windows)]
fn sample_headroom() -> Option<Option<MemoryHeadroom>> {
    use std::sync::atomic::AtomicBool;
    use std::time::Instant;

    static BELOW_MIN_RAM: AtomicBool = AtomicBool::new(false);
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    static NEXT_SAMPLE_MS: AtomicU64 = AtomicU64::new(0);

    sample_headroom_with(
        kept_cap(),
        &BELOW_MIN_RAM,
        &NEXT_SAMPLE_MS,
        || EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64,
        crate::host::physical_memory,
        crate::host::system_commit,
    )
}

#[cfg(any(windows, test))]
fn sample_headroom_with(
    cap: Option<u64>,
    below_min_ram: &std::sync::atomic::AtomicBool,
    next: &AtomicU64,
    now_ms: impl FnOnce() -> u64,
    physical_memory: impl FnOnce() -> Option<crate::host::PhysicalMemory>,
    system_commit: impl FnOnce() -> Option<(u64, u64)>,
) -> Option<Option<MemoryHeadroom>> {
    if cap.is_some() || below_min_ram.load(Relaxed) || !claim_headroom_sample(next, now_ms()) {
        return None;
    }
    let Some(ram) = physical_memory() else { return Some(None) };
    if ram.total_bytes < MIN_RAM {
        below_min_ram.store(true, Relaxed);
        return Some(None);
    }
    Some(Some(MemoryHeadroom {
        total_ram: ram.total_bytes,
        avail_ram: ram.available_bytes,
        commit_headroom: system_commit().map(|(used, limit)| limit.saturating_sub(used)),
    }))
}

#[cfg(not(windows))]
fn sample_headroom() -> Option<Option<MemoryHeadroom>> {
    None
}

fn allows_high_tier(headroom: Option<MemoryHeadroom>, prev_high_tier: bool) -> bool {
    const ENTER_AVAIL: u64 = 8 << 30;
    const STAY_AVAIL: u64 = 6 << 30;
    const ENTER_COMMIT: u64 = 512 << 20;
    const STAY_COMMIT: u64 = 256 << 20;

    // Windows can grow the page file in small steps even with ample free
    // RAM. Use lower exit thresholds so each step need not flush the cache.
    let (min_avail, min_commit) = if prev_high_tier {
        (STAY_AVAIL, STAY_COMMIT)
    } else {
        (ENTER_AVAIL, ENTER_COMMIT)
    };
    headroom.is_some_and(|m| {
        m.total_ram >= MIN_RAM && m.avail_ram >= min_avail && m.commit_headroom.is_some_and(|h| h >= min_commit)
    })
}

/// The ceiling and whether the higher automatic tier is active. An explicit
/// cap wins even without a budget. Card pressure can still evict earlier in
/// [`Store::trim`], regardless of the ceiling.
fn kept_limit(
    target: Option<u64>,
    headroom: Option<MemoryHeadroom>,
    prev_high_tier: bool,
    cap: Option<u64>,
) -> (u64, bool) {
    const SMALL_TARGET: u64 = 12 << 30;
    const SMALL_CEILING: u64 = 512 << 20;
    const MAX_CEILING: u64 = 2048 << 20;

    if let Some(cap) = cap {
        return (cap, false);
    }
    let Some(target) = target else { return (0, false) };
    if target <= SMALL_TARGET || !allows_high_tier(headroom, prev_high_tier) {
        return ((target / 24).clamp(128 << 20, SMALL_CEILING), false);
    }
    // Reach 10% at 15 GiB without a jump as the budget crosses 12 GiB.
    let ramp = SMALL_CEILING + (target - SMALL_TARGET) / 3;
    (ramp.min(target / 10).min(MAX_CEILING), true)
}

/// The kept-side ceiling `limit` ([`kept_limit`], a launch limit included)
/// at the system's commit `pressure` (`crate::commit_pressure`): as it is
/// when normal, half when tight, nothing kept when critical. A kept texture
/// dropped for it leaves as any other ([`Store::drop_oldest`]): its memory
/// goes once the submissions running at the drop have finished.
fn kept_limit_under(limit: u64, pressure: crate::commit_pressure::CommitPressure) -> u64 {
    use crate::commit_pressure::CommitPressure;
    match pressure {
        CommitPressure::Normal => limit,
        CommitPressure::Tight => limit / 2,
        CommitPressure::Critical => 0,
    }
}

/// `LARP_KEPT_MIPS_MB=<n>`: an optional override of [`kept_limit`], in MiB.
fn kept_cap() -> Option<u64> {
    static CAP: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *CAP.get_or_init(|| {
        let cap = parse_kept_cap(std::env::var("LARP_KEPT_MIPS_MB").ok().as_deref());
        if let Some(bytes) = cap {
            tracing::info!(mb = bytes >> 20, "kept mip levels: no more than this kept (LARP_KEPT_MIPS_MB)");
        }
        cap
    })
}

fn parse_kept_cap(value: Option<&str>) -> Option<u64> {
    let mb: u64 = value?.trim().parse().ok()?;
    Some(mb.min(1 << 20) << 20)
}

#[cfg(test)]
mod kept_cap_tests {
    use super::{AtomicU64, MemoryHeadroom, Mips, Mutex, Name, Store, kept_limit, kept_limit_under, parse_kept_cap};
    use crate::commit_pressure::CommitPressure;
    use std::sync::atomic::AtomicBool;

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    const LARGE_CARD: crate::cardmem::Figures = crate::cardmem::Figures { budget: 24 * GIB, system: 24 * GIB, used: 0 };
    const HEALTHY: MemoryHeadroom = MemoryHeadroom {
        total_ram: 30 * GIB,
        avail_ram: 8 * GIB,
        commit_headroom: Some(512 * MIB),
    };

    #[test]
    fn commit_pressure_halves_then_empties_the_kept_side_and_normal_changes_nothing() {
        // Every ceiling kept_limit can give: the floor, a target's, the
        // base top, the high-tier top, a launch limit, none.
        for limit in [128 << 20, 320 << 20, 512 << 20, 1024 << 20, 2048 << 20, 0, u64::MAX] {
            assert_eq!(kept_limit_under(limit, CommitPressure::Normal), limit, "normal: {limit}");
            assert_eq!(kept_limit_under(limit, CommitPressure::Tight), limit / 2, "tight: {limit}");
            assert_eq!(kept_limit_under(limit, CommitPressure::Critical), 0, "critical: {limit}");
        }
        // Base tier: a 7.5 GiB target's 320 MiB.
        let (target, high) = kept_limit(Some(7680 << 20), None, false, None);
        assert!(!high);
        assert_eq!(kept_limit_under(target, CommitPressure::Tight), 160 << 20);
        // High tier: a 24 GiB target's 2048 MiB ceiling halves under Tight.
        let (high_ceiling, high) = kept_limit(Some(24 * GIB), Some(HEALTHY), false, None);
        assert!(high);
        assert_eq!(high_ceiling, 2048 * MIB);
        assert_eq!(kept_limit_under(high_ceiling, CommitPressure::Tight), 1024 * MIB);
        assert_eq!(kept_limit_under(high_ceiling, CommitPressure::Critical), 0);
    }

    #[derive(Default)]
    struct FrozenFrame {
        mips: Mutex<Option<Mips>>,
        trimmed: super::SubmissionTrim,
        next: AtomicU64,
        below_min_ram: AtomicBool,
        ram_queries: usize,
        commit_queries: usize,
        figures_queries: usize,
        locks: usize,
        card_look: u64,
    }

    impl FrozenFrame {
        // The title frame stays fixed while submission time advances.
        const FRAME: u64 = 7;

        fn store(&mut self) -> &mut Store {
            &mut self.mips.get_mut().unwrap().get_or_insert_with(Mips::default).store
        }

        // Stand in for four 512 MiB textures without allocating GPU resources.
        fn fill(&mut self) {
            let store = self.store();
            for index in 1..=4 {
                store.kept.insert(u64::from(index), Name { path: 0, index, first: 0 });
            }
            store.kept_bytes = 2 * GIB;
        }

        fn submit(&mut self, now_ms: u64, reading: MemoryHeadroom, cap: Option<u64>) {
            self.submit_with_card(now_ms, reading, cap, Some(LARGE_CARD), 512 * MIB);
        }

        fn submit_with_card(
            &mut self,
            now_ms: u64,
            reading: MemoryHeadroom,
            cap: Option<u64>,
            figures: Option<crate::cardmem::Figures>,
            bytes: u64,
        ) {
            let sample = || super::sample_headroom_with(
                cap,
                &self.below_min_ram,
                &self.next,
                || now_ms,
                || {
                    self.ram_queries += 1;
                    Some(crate::host::PhysicalMemory {
                        total_bytes: reading.total_ram,
                        available_bytes: reading.avail_ram,
                    })
                },
                || {
                    self.commit_queries += 1;
                    reading.commit_headroom.map(|free| (GIB, GIB + free))
                },
            );
            let recheck = || {
                // This frame recheck happens once per lock, even if the trim is skipped.
                self.locks += 1;
                Self::FRAME
            };
            let trim = |store: &mut Store| {
                let budget = || {
                    self.figures_queries += 1;
                    (figures, cap, self.card_look)
                };
                store.trim_with(Self::FRAME, budget, || 0, || Some([0, 0]), |s, _| drop_bytes(s, Self::FRAME, bytes));
            };
            super::submission_with(&self.trimmed, Self::FRAME, || self.card_look, sample, |sample| {
                super::trim_store_for_submission(&self.mips, &self.trimmed, sample, recheck, || self.card_look, trim);
            });
        }
    }

    #[test]
    fn empty_submission_checks_an_unseen_frame_without_a_host_sample() {
        let mut frame = FrozenFrame::default();
        frame.submit(0, HEALTHY, Some(GIB));
        assert_eq!((frame.ram_queries, frame.commit_queries, frame.figures_queries), (0, 0, 1));
        let store = frame.store();
        assert_eq!((store.limit, store.looked), (GIB, Some(FrozenFrame::FRAME)));
    }

    // Model the kept side and pending drops without allocating GPU textures.
    fn drop_texture(store: &mut Store, frame: u64) -> Option<u64> {
        drop_bytes(store, frame, 512 * MIB)
    }

    fn drop_bytes(store: &mut Store, frame: u64, bytes: u64) -> Option<u64> {
        store.kept.pop_first()?;
        store.kept_bytes -= bytes;
        super::push_going(&mut store.going, frame, frame, bytes);
        Some(bytes)
    }

    fn keep_texture(store: &mut Store, index: u32, bytes: u64) {
        store.kept.insert(u64::from(index), Name { path: 0, index, first: 0 });
        store.kept_bytes += bytes;
    }

    fn worker_release(store: &mut Store, frame: u64, index: u32) {
        worker_release_bytes(store, frame, index, 512 * MIB);
    }

    fn worker_release_bytes(store: &mut Store, frame: u64, index: u32, bytes: u64) {
        keep_texture(store, index, bytes);
        store.trim_with(
            frame,
            || panic!("worker queried the card budget"),
            || panic!("worker checked finished submissions"),
            || panic!("worker queried the texture heaps"),
            |s, _| drop_bytes(s, frame, bytes),
        );
    }

    const SMALL_RAM: MemoryHeadroom = MemoryHeadroom { total_ram: 16 * GIB, ..HEALTHY };
    const CARD: crate::cardmem::Figures = crate::cardmem::Figures { budget: 8 * GIB, system: 8 * GIB, used: 7 * GIB };
    const ENTRY: u64 = 16 * MIB;

    #[test]
    fn sweep_pending_survives_completed_frames_until_the_piece_is_returned() {
        let mut store = Store::default();
        for index in 1..=4 {
            keep_texture(&mut store, index, 400 * MIB);
        }
        assert_eq!(crate::texheap::sweep_taken(300 * MIB, 400 * MIB), 0);
        let card = crate::cardmem::Figures { used: 7824 * MIB, ..CARD };
        // 7824 + 512 reserve - 7936 target = 400 MiB. The fence has
        // passed, but the texture still has another owner for two looks.
        for (frame, pending, free) in [(1, 0, 0), (61, 400, 0), (121, 500, 0), (181, 0, 400)] {
            store.trim_with(
                frame,
                || (Some(card), Some(2 * GIB), frame),
                || frame,
                || Some([2 * GIB, crate::texheap::sweep_taken(2 * GIB - free * MIB, pending * MIB)]),
                |s, _| drop_bytes(s, frame, 400 * MIB),
            );
            assert_eq!(store.kept_bytes, 1200 * MIB, "frame {frame}");
            assert_eq!(store.pressure_need, 0);
        }
        store.trim_with(
            241,
            || (Some(card), Some(2 * GIB), 241),
            || 241,
            || Some([2 * GIB, crate::texheap::sweep_taken(2 * GIB, 350 * MIB)]),
            |s, _| drop_bytes(s, 241, 400 * MIB),
        );
        assert_eq!(store.kept_bytes, 800 * MIB, "50 MiB still missing");
    }

    #[test]
    fn frozen_card_recovery_cancels_the_cached_deficit() {
        let mut frame = FrozenFrame::default();
        let mut card = crate::cardmem::Figures { used: 7680 * MIB, ..CARD };
        frame.submit_with_card(0, SMALL_RAM, None, Some(card), ENTRY);
        assert_eq!(frame.store().pressure_need, 256 * MIB);
        for step in 1..=8 {
            // A heap growth check refreshed the card while the title frame stood still.
            card.used -= 64 * MIB;
            frame.card_look += 1;
            frame.submit_with_card(step * 250, SMALL_RAM, None, Some(card), ENTRY);
        }
        for index in 1..=20 {
            worker_release_bytes(frame.store(), FrozenFrame::FRAME, index, ENTRY);
        }
        assert_eq!(frame.store().kept.len(), 20);
        assert_eq!((frame.ram_queries, frame.commit_queries, frame.figures_queries, frame.locks), (1, 0, 9, 9));
    }

    #[test]
    fn frozen_card_missing_budget_revokes_the_ceiling() {
        for populated in [false, true] {
            let mut frame = FrozenFrame::default();
            frame.submit_with_card(0, SMALL_RAM, None, Some(CARD), ENTRY);
            let release = |frame: &mut FrozenFrame| {
                for index in 1..=20 {
                    worker_release_bytes(frame.store(), FrozenFrame::FRAME, index, ENTRY);
                }
            };
            if populated {
                release(&mut frame);
                assert_eq!(frame.store().kept_bytes, 320 * MIB);
            }
            frame.card_look += 1;
            frame.submit_with_card(250, SMALL_RAM, None, None, ENTRY);
            if !populated {
                release(&mut frame);
            }
            assert_eq!(frame.store().kept_bytes, 0, "populated: {populated}");
            assert_eq!((frame.ram_queries, frame.commit_queries, frame.figures_queries, frame.locks), (1, 0, 2, 2));
        }
    }

    #[test]
    fn frozen_card_unchanged_submissions_and_workers_skip_queries() {
        let mut frame = FrozenFrame::default();
        frame.submit_with_card(0, SMALL_RAM, None, Some(CARD), ENTRY);
        for index in 1..=20 {
            frame.submit_with_card(u64::from(index) * 250, SMALL_RAM, None, Some(CARD), ENTRY);
            worker_release_bytes(frame.store(), FrozenFrame::FRAME, index, ENTRY);
        }
        assert_eq!(frame.store().kept_bytes, 320 * MIB);
        assert_eq!((frame.ram_queries, frame.commit_queries, frame.figures_queries, frame.locks), (1, 0, 1, 1));
    }

    #[test]
    fn empty_submission_expires_completed_drops_with_a_zero_limit() {
        let mut store = Store::default();
        let figures = crate::cardmem::Figures { budget: 8 * GIB, system: 8 * GIB, used: 0 };
        for frame in 1..=2 * super::GOING_FRAMES {
            assert!(store.kept.is_empty());
            store.trim_with(
                frame,
                || (Some(figures), Some(0), 0),
                || frame - 1,
                || panic!("no card pressure"),
                |s, _| drop_texture(s, frame),
            );
            worker_release(&mut store, frame, 1);
            assert!(store.kept.is_empty());
            assert_eq!(store.going.len() as u64, frame.min(super::GOING_FRAMES), "frame {frame}");
            assert_eq!(store.going.back(), Some(&(frame, frame, 512 * MIB)));
        }
    }

    #[test]
    fn no_budget_is_reported_only_when_there_was_something_to_trim() {
        // The premise counter is process-wide. Only the child reads or increments it.
        const CHILD: &str = "LARP_TEST_MIP_BUDGET_CHILD";
        const NAME: &str = "mips::kept_cap_tests::no_budget_is_reported_only_when_there_was_something_to_trim";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().expect("this test binary"))
                .args(["--exact", NAME])
                .env(CHILD, "1")
                .output()
                .expect("the test binary started again");
            let report = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && report.contains("test result: ok. 1 passed;"),
                "{report}\n{}",
                String::from_utf8_lossy(&out.stderr)
            );
            return;
        }

        for had_kept in [false, true] {
            let mut store = Store::default();
            if had_kept {
                keep_texture(&mut store, 1, 512 * MIB);
            }
            store.trim_with(1, || (None, None, 0), || 0, || panic!("no card budget"), |s, _| drop_texture(s, 1));
            assert!(store.kept.is_empty());
            assert_eq!(super::WRONG[super::KEPT_NO_BUDGET].load(super::Relaxed), u64::from(had_kept));
        }
    }

    #[test]
    fn empty_submission_carries_card_pressure_into_worker_releases() {
        let frame = FrozenFrame::FRAME;
        let figures = crate::cardmem::Figures { budget: 8 * GIB, system: 8 * GIB, used: 8 * GIB };
        for heaps in [Some([0, 0]), None] {
            let mut store = Store::default();
            let mut heap_queries = 0;
            store.trim_with(
                frame,
                || (Some(figures), Some(GIB), 0),
                || 0,
                || {
                    heap_queries += 1;
                    heaps
                },
                |s, _| drop_texture(s, frame),
            );
            assert_eq!(store.limit, GIB);
            // The 256 MiB margin plus 512 MiB reserve needs two 512 MiB drops.
            worker_release(&mut store, frame, 1);
            assert_eq!((store.going.len(), store.kept_bytes), (1, 0), "heaps: {heaps:?}");
            worker_release(&mut store, frame, 2);
            assert_eq!((store.going.len(), store.kept_bytes), (1, 0), "heaps: {heaps:?}");
            assert_eq!(store.going.back(), Some(&(frame, frame, 1024 * MIB)));
            worker_release(&mut store, frame, 3);
            assert_eq!((store.going.len(), store.kept_bytes), (1, 512 * MIB), "heaps: {heaps:?}");
            assert_eq!(store.going.back(), Some(&(frame, frame, 1024 * MIB)));
            assert_eq!(heap_queries, 1);
        }
    }

    #[test]
    fn fresh_and_cached_drops_distinguish_the_ceiling_from_the_target() {
        use crate::cardmem::KeptDrop;

        let figures = crate::cardmem::Figures { budget: 8 * GIB, system: 8 * GIB, used: 8 * GIB };
        for (cap, expected) in [(256 * MIB, KeptDrop::Ceiling), (GIB, KeptDrop::Target)] {
            let mut store = Store::default();
            let mut reasons = Vec::new();
            // The first drop leaves 256 MiB of pressure for the next release.
            for index in 1..=2 {
                keep_texture(&mut store, index, 512 * MIB);
                store.trim_with(
                    1,
                    || {
                        assert_eq!(index, 1, "same-frame release queried the card");
                        (Some(figures), Some(cap), 0)
                    },
                    || 0,
                    || Some([0, 0]),
                    |s, why| {
                        let bytes = drop_texture(s, 1)?;
                        reasons.push(why);
                        Some(bytes)
                    },
                );
            }
            assert_eq!(reasons, [expected, expected]);
            assert_eq!(store.pressure_need, 0);
        }
    }

    #[test]
    fn ceiling_drops_count_once_against_fresh_and_cached_pressure() {
        let frame = FrozenFrame::FRAME;
        let figures = crate::cardmem::Figures { budget: 8 * GIB, system: 8 * GIB, used: 8 * GIB };
        for already_kept in [true, false] {
            let mut store = Store::default();
            if already_kept {
                keep_texture(&mut store, 1, 512 * MIB);
            }
            store.trim_with(
                frame,
                || (Some(figures), Some(256 * MIB), 0),
                || 0,
                || Some([0, 0]),
                |s, _| drop_texture(s, frame),
            );
            if !already_kept {
                worker_release(&mut store, frame, 1);
            }
            assert_eq!(store.going.len(), 1);
            assert_eq!(store.pressure_need, 256 * MIB, "already kept: {already_kept}");

            // A new frame with no pressure cancels the unsatisfied balance.
            store.trim_with(
                frame + 1,
                || (Some(crate::cardmem::Figures { used: 0, ..figures }), Some(GIB), 0),
                || frame,
                || panic!("no card pressure"),
                |s, _| drop_texture(s, frame + 1),
            );
            worker_release(&mut store, frame + 1, 2);
            assert_eq!(store.kept_bytes, 512 * MIB);
        }
    }

    #[test]
    fn empty_submission_refreshes_the_limit_before_same_frame_releases() {
        let mut frame = FrozenFrame::default();
        frame.fill();
        frame.submit(0, HEALTHY, None);
        let store = frame.store();
        assert_eq!((store.high_tier, store.limit, store.looked), (true, 2 * GIB, Some(FrozenFrame::FRAME)));
        store.kept.clear();
        store.kept_bytes = 0;

        frame.submit(250, MemoryHeadroom { avail_ram: 5 * GIB, ..HEALTHY }, None);
        let store = frame.store();
        let submitted = (store.high_tier, store.limit, store.looked);

        // Model the kept side after each worker release, without a GPU.
        for index in 1..=2 {
            worker_release(store, FrozenFrame::FRAME, index);
            assert_eq!(store.kept_bytes, 512 * MIB);
        }
        assert_eq!(submitted, (false, 512 * MIB, Some(FrozenFrame::FRAME)));
        assert_eq!(frame.figures_queries, 2);
    }

    #[test]
    fn frozen_frame_revokes_the_high_tier_on_the_next_due_submission() {
        let mut frame = FrozenFrame::default();
        for (start, pressure) in [
            (0, MemoryHeadroom { avail_ram: 5 * GIB, ..HEALTHY }),
            (500, MemoryHeadroom { commit_headroom: Some(255 * MIB), ..HEALTHY }),
        ] {
            frame.fill();
            frame.submit(start, HEALTHY, None);
            let store = frame.store();
            assert!(store.high_tier);
            assert_eq!(store.limit, 2 * GIB);
            assert_eq!(store.kept.len(), 4);
            frame.submit(start + 249, pressure, None);
            assert_eq!(frame.store().kept_bytes, 2 * GIB);
            frame.submit(start + 250, pressure, None);
            let store = frame.store();
            assert!(!store.high_tier, "pressure at {} ms", start + 250);
            assert_eq!(store.limit, 512 * MIB);
            assert_eq!(store.kept_bytes, 512 * MIB);
            assert_eq!(store.kept.keys().copied().collect::<Vec<_>>(), [4]);
        }
        assert_eq!((frame.ram_queries, frame.commit_queries, frame.locks), (4, 4, 4));
    }

    #[test]
    fn frozen_frame_override_skips_queries_and_repeated_locks() {
        let mut frame = FrozenFrame::default();
        frame.fill();
        let cap = parse_kept_cap(Some("1024"));
        for ms in [0, 1, 250, 500] {
            frame.submit(ms, HEALTHY, cap);
        }
        assert_eq!((frame.ram_queries, frame.commit_queries, frame.locks), (0, 0, 1));
        assert_eq!(frame.store().limit, GIB);
        assert_eq!(frame.store().kept_bytes, GIB);
    }

    #[test]
    fn frozen_frame_before_deadline_skips_queries_and_locks() {
        let mut frame = FrozenFrame::default();
        frame.fill();
        frame.submit(0, HEALTHY, None);
        assert_eq!((frame.ram_queries, frame.commit_queries, frame.locks), (1, 1, 1));
        for ms in [0, 1, 125, 249] {
            frame.submit(ms, HEALTHY, None);
        }
        assert_eq!((frame.ram_queries, frame.commit_queries, frame.locks), (1, 1, 1));
    }

    #[test]
    fn frozen_frame_below_minimum_ram_stops_sampling() {
        let mut frame = FrozenFrame::default();
        frame.fill();
        for ms in [0, 250, 500] {
            frame.submit(ms, MemoryHeadroom { total_ram: 16 * GIB, ..HEALTHY }, None);
        }
        assert_eq!((frame.ram_queries, frame.commit_queries, frame.locks), (1, 0, 1));
        assert_eq!(frame.store().kept_bytes, 512 * MIB);
    }

    #[test]
    fn a_late_sample_reaches_the_store_after_another_submission_trimmed() {
        let mips = super::Mutex::new(None);
        let trimmed = super::SubmissionTrim::default();
        let mut checks = 0;
        super::trim_store_for_submission(&mips, &trimmed, None, || 7, || 0, |store| {
            store.looked = Some(7);
            checks += 1;
        });
        super::trim_store_for_submission(&mips, &trimmed, Some(Some(HEALTHY)), || 7, || 0, |store| {
            assert_eq!(store.looked, None);
            assert_eq!(store.headroom.map(|m| m.avail_ram), Some(8 * GIB));
            checks += 1;
        });
        assert_eq!(checks, 2);
    }

    #[test]
    fn idle_store_preserves_the_high_tier_only_while_headroom_holds() {
        let stay = MemoryHeadroom { total_ram: 64 * GIB, avail_ram: 16 * GIB, commit_headroom: Some(300 * MIB) };
        for pressure in [
            None,
            Some(MemoryHeadroom { total_ram: 30 * GIB - 1, ..stay }),
            Some(MemoryHeadroom { avail_ram: 6 * GIB - 1, ..stay }),
            Some(MemoryHeadroom { commit_headroom: Some(256 * MIB - 1), ..stay }),
            Some(MemoryHeadroom { commit_headroom: None, ..stay }),
        ] {
            let mut store: Store = Store { high_tier: true, ..Store::default() };
            let mut queries = 0;
            let mut submit = |store: &mut Store, sample| {
                store.update_headroom(sample);
                let budget = || {
                    queries += 1;
                    (Some(LARGE_CARD), None, 0)
                };
                let frame = FrozenFrame::FRAME;
                store.trim_with(frame, budget, || 0, || panic!("no card pressure"), |s, _| drop_texture(s, frame));
            };
            submit(&mut store, Some(stay));
            assert!(store.high_tier);
            submit(&mut store, pressure);
            assert!(!store.high_tier);
            assert_eq!(store.looked, Some(FrozenFrame::FRAME));
            submit(&mut store, Some(stay));
            assert!(!store.high_tier);
            assert_eq!(queries, 3);
        }
    }

    #[test]
    fn fresh_headroom_invalidates_a_limit_checked_earlier_this_frame() {
        // Neither the automatic ceiling nor a parsed override can reach this sentinel.
        let mut store: Store = Store {
            looked: Some(crate::frame::current()),
            limit: u64::MAX,
            pressure_need: GIB,
            ..Store::default()
        };
        store.kept.insert(1, Name { path: 0, index: 0, first: 0 });
        store.update_headroom(Some(HEALTHY));
        assert_eq!(store.looked, None);
        assert_eq!(store.pressure_need, 0);
        store.trim();
        assert_ne!(store.limit, u64::MAX);
    }

    #[test]
    fn small_targets_keep_the_same_limit_regardless_of_ram() {
        for sample in [None, Some(HEALTHY)] {
            assert_eq!(kept_limit(Some(0), sample, false, None), (128 * MIB, false));
            assert_eq!(kept_limit(Some(7680 * MIB), sample, false, None), (320 * MIB, false));
            assert_eq!(kept_limit(Some(8 * GIB), sample, false, None), (357_913_941, false));
            assert_eq!(kept_limit(Some(12 * GIB), sample, true, None), (512 * MIB, false));
        }
    }

    #[test]
    fn insufficient_ram_or_missing_readings_disable_the_high_tier() {
        for sample in [
            None,
            Some(MemoryHeadroom { total_ram: 30 * GIB - 1, ..HEALTHY }),
            Some(MemoryHeadroom { commit_headroom: None, ..HEALTHY }),
        ] {
            for prev in [false, true] {
                assert_eq!(kept_limit(Some(24 * GIB), sample, prev, None), (512 * MIB, false));
            }
        }
    }

    #[test]
    fn with_at_least_30_gib_of_ram_large_targets_ramp_to_ten_percent_up_to_two_gib() {
        for total_ram in [30 * GIB, 64 * GIB] {
            let sample = Some(MemoryHeadroom { total_ram, ..HEALTHY });
            let limit = |target| kept_limit(Some(target), sample, false, None);
            assert_eq!(limit(12 * GIB + 1), (512 * MIB, true));
            assert_eq!(limit(13 * GIB), (894_784_853, true));
            assert_eq!(limit(15 * GIB), (1536 * MIB, true));
            assert_eq!(limit(16 * GIB), (1_717_986_918, true));
            assert_eq!(limit(20 * GIB), (2048 * MIB, true));
            assert_eq!(limit(24 * GIB), (2048 * MIB, true));
            assert_eq!(limit(u64::MAX), (2048 * MIB, true));
        }
    }

    #[test]
    fn ram_and_commit_pressure_each_require_recovery_before_reentering_the_high_tier() {
        let mut high = false;
        let mut check = |avail_ram, commit, expected| {
            let sample = MemoryHeadroom { total_ram: 64 * GIB, avail_ram, commit_headroom: Some(commit) };
            let result = kept_limit(Some(24 * GIB), Some(sample), high, None);
            assert_eq!(result, expected, "available {avail_ram}, commit headroom {commit}, previously high {high}");
            high = result.1;
        };
        let enabled = (2048 * MIB, true);
        let disabled = (512 * MIB, false);
        check(16 * GIB, 18 * GIB, enabled);
        check(16 * GIB, 298 * MIB, enabled);
        check(6 * GIB, 256 * MIB, enabled);
        check(6 * GIB - 1, 512 * MIB, disabled);
        check(8 * GIB - 1, 512 * MIB, disabled);
        check(8 * GIB, 512 * MIB, enabled);
        check(8 * GIB, 256 * MIB - 1, disabled);
        check(8 * GIB, 512 * MIB - 1, disabled);
        check(8 * GIB, 512 * MIB, enabled);
    }

    #[test]
    fn explicit_limits_override_both_automatic_ceilings() {
        let tight = MemoryHeadroom { avail_ram: GIB, commit_headroom: Some(64 * MIB), ..HEALTHY };
        for sample in [None, Some(tight), Some(HEALTHY)] {
            for target in [8 * GIB, 12 * GIB, 16 * GIB, 24 * GIB] {
                for cap in [0, 256 * MIB, 1024 * MIB, 3072 * MIB] {
                    assert_eq!(kept_limit(Some(target), sample, true, Some(cap)), (cap, false));
                }
            }
        }
    }

    #[test]
    fn with_no_card_budget_only_an_explicit_limit_keeps_anything() {
        assert_eq!(kept_limit(None, Some(HEALTHY), true, None), (0, false));
        assert_eq!(kept_limit(None, None, false, Some(256 * MIB)), (256 * MIB, false));
        assert_eq!(kept_limit(None, None, false, Some(0)), (0, false));
    }

    #[test]
    fn the_cap_is_megabytes_and_unset_or_unreadable_is_no_cap() {
        assert_eq!(parse_kept_cap(None), None);
        assert_eq!(parse_kept_cap(Some("")), None);
        assert_eq!(parse_kept_cap(Some("lots")), None);
        assert_eq!(parse_kept_cap(Some("-1")), None);
        assert_eq!(parse_kept_cap(Some(" 512 ")), Some(512 << 20));
        assert_eq!(parse_kept_cap(Some("0")), Some(0));
        // Never overflows.
        assert_eq!(parse_kept_cap(Some("18446744073709551615")), Some(1 << 40));
    }

    #[test]
    fn content_index_tracks_finer_and_coarser_levels_and_cleans_up() {
        let mut idx = super::ContentIndex::default();
        let mip0 = super::Name { path: 10, index: 20, first: 0 };
        let mip2 = super::Name { path: 10, index: 20, first: 2 };
        let mip4 = super::Name { path: 10, index: 20, first: 4 };
        let other = super::Name { path: 10, index: 21, first: 0 };

        idx.insert(mip2);
        idx.insert(mip2); // idempotent
        idx.insert(mip4);
        idx.insert(other);

        assert!(!idx.has_finer(mip2));
        assert!(idx.has_finer(mip4));
        assert!(!idx.has_finer(other));

        idx.insert(mip0);
        assert!(idx.has_finer(mip2));
        assert!(idx.has_finer(mip4));
        let mut coarser: Vec<_> = idx
            .0
            .get(&(mip0.path, mip0.index))
            .unwrap()
            .iter()
            .copied()
            .filter(|&first| first > mip0.first)
            .collect();
        coarser.sort_unstable();
        assert_eq!(coarser, vec![2, 4]);

        idx.remove(mip0);
        assert!(!idx.has_finer(mip2));
        idx.remove(mip2);
        idx.remove(mip4);
        assert!(!idx.0.contains_key(&(10, 20)));
        assert!(idx.0.contains_key(&(10, 21)));
    }
}

#[cfg(test)]
mod kept_drop_tests {
    use super::{Arc, Hosted, Mips, Mutex, Name, Room, Stored, drop_reason};
    use crate::cardmem::KeptDrop;

    const MB: u64 = 1 << 20;

    #[test]
    fn placement_survives_registry_release_under_mips() {
        let _state = crate::host::test_retirement_state(0, 0);
        let handle = super::HANDLE | 0xfff2 << 24 | 1;
        let key = [3, 0, 0, 0, 256, 0, 256, 0x1_0001, 28, 1, 0, 0, 0, 0];
        let shape = crate::texevents::handle_shape(&key, 0).expect("a plain texture has a layout");
        let (hosted, refs) = Hosted::counted_mip();
        crate::texevents::handle_shows(handle, key, 0, shape, hosted);
        let mips = Mutex::new(None);
        let locked = super::with_locked_mips(mips.lock().unwrap(), |_| {
            crate::texevents::handle_released(handle);
            refs()
        });
        assert_eq!(locked, [2, 1], "releasing REGISTRY must not release the owners under MIPS");
        assert_eq!(refs(), [0, 0]);
    }

    #[test]
    fn eviction_releases_the_last_hosted_reference_after_unlocking_mips() {
        let mips = Arc::new(Mutex::new(None));
        let lock = Arc::downgrade(&mips);
        let (send, dropped) = std::sync::mpsc::channel();
        let hosted = Hosted::with_drop_probe(move || {
            let unlocked = lock.upgrade().is_some_and(|mips| mips.try_lock().is_ok());
            let _ = send.send(unlocked);
        });
        super::trim_store_for_submission(&mips, &Default::default(), None, || 0, || 0, |store| {
            let name = Name { path: 0, index: 1, first: 0 };
            store.kept.insert(1, name);
            store.kept_bytes = MB;
            let entry = Stored { hosted, key: [0; 14], users: 0, since: 1, bytes: MB, seen: 0, hashes: None };
            store.insert_entry(name, entry);
            assert_eq!(store.drop_oldest(0, KeptDrop::Target), Some(MB));
        });
        assert_eq!(dropped.try_recv(), Ok(true), "Hosted must drop after unlocking and before returning");
    }

    #[test]
    fn commit_pressure_trim_releases_evicted_hosted_references_after_unlocking_mips() {
        let mips = Arc::new(Mutex::new(Some(Mips::default())));
        let lock = Arc::downgrade(&mips);
        let (send, dropped) = std::sync::mpsc::channel();
        let hosted = Hosted::with_drop_probe(move || {
            let unlocked = lock.upgrade().is_some_and(|mips| mips.try_lock().is_ok());
            let _ = send.send(unlocked);
        });
        {
            let mut guard = mips.lock().unwrap();
            let store = &mut guard.as_mut().unwrap().store;
            store.limit = 16 * MB;
            store.ceiling = 16 * MB;
            let name = Name { path: 0, index: 2, first: 0 };
            store.kept.insert(1, name);
            store.kept_bytes = MB;
            let entry = Stored { hosted, key: [0; 14], users: 0, since: 1, bytes: MB, seen: 0, hashes: None };
            store.insert_entry(name, entry);
        }
        super::trim_kept_in(&mips, crate::commit_pressure::CommitPressure::Critical, 1);
        assert_eq!(
            dropped.try_recv(),
            Ok(true),
            "trim_kept_in must drop evicted Hosted references after unlocking MIPS"
        );
    }

    /// A drop over the kept side's own ceiling is the ceiling's, also at a
    /// look at the card where the heaps are short (the ceiling goes first):
    /// only a kept side under its ceiling drops for the card's target.
    #[test]
    fn a_drop_is_the_ceilings_when_over_it_and_the_targets_only_under_it() {
        let short = Some(Room { free: 10 * MB, asked: 50 * MB });
        assert_eq!(drop_reason(320 * MB, 400 * MB, None), Some(KeptDrop::Ceiling));
        assert_eq!(drop_reason(320 * MB, 400 * MB, short), Some(KeptDrop::Ceiling));
        assert_eq!(drop_reason(320 * MB, 200 * MB, short), Some(KeptDrop::Target));
        // No budget: the ceiling is zero and nothing is kept, whatever the
        // heaps' room.
        let roomy = Some(Room { free: 100 * MB, asked: 0 });
        assert_eq!(drop_reason(0, 0, roomy), Some(KeptDrop::Ceiling));
    }

    /// Under the ceiling, with no look or with the room the target asks
    /// for, nothing is dropped; at the ceiling is not over it.
    #[test]
    fn a_kept_side_under_its_ceiling_with_room_stays() {
        assert_eq!(drop_reason(320 * MB, 200 * MB, None), None);
        assert_eq!(drop_reason(320 * MB, 320 * MB, None), None);
        assert_eq!(drop_reason(320 * MB, 200 * MB, Some(Room { free: 50 * MB, asked: 50 * MB })), None);
    }
}

/// The bytes of the kept textures (`crate::hostmem`'s line), under the
/// handles' lock.
pub(crate) fn kept_bytes() -> u64 {
    with_mips(|m| m.store.kept_bytes)
}

/// Holds the kept textures to their ceiling at the system's commit
/// `pressure` (`crate::commit_pressure`, when its level rises) at once,
/// not at the next keep or the next frame's first submission
/// ([`Store::trim_for_commit_pressure`]). With no store yet nothing is kept,
/// and none is made.
///
/// Lock order: takes the handles' lock ([`MIPS`]) as [`release`] does,
/// and the caller holds no lock. Evicted owners are released after unlocking.
pub(crate) fn trim_kept(pressure: crate::commit_pressure::CommitPressure) {
    trim_kept_in(&MIPS, pressure, crate::frame::current());
}

fn trim_kept_in(mips: &Mutex<Option<Mips>>, pressure: crate::commit_pressure::CommitPressure, frame: u64) {
    let mut guard = TextureLock::new(mips.lock().unwrap_or_else(|e| e.into_inner()));
    let deferred = if let Some(m) = guard.as_mut() {
        let _zone = larp_tracy::zone!("mips: trim kept textures for commit pressure");
        m.store.trim_for_commit_pressure(pressure, frame);
        std::mem::take(&mut m.store.deferred)
    } else {
        Vec::new()
    };
    drop(guard);
    drop(deferred);
}

/// Replaces the process-wide mip store with `textures` kept under `ceiling`,
/// for isolated single-test child processes exercising `commit_pressure::note`
/// -> [`trim_kept`] -> `crate::host::retire`.
#[cfg(test)]
pub(crate) fn test_seed_kept(ceiling: u64, textures: Vec<(u32, Arc<Hosted>, u64)>) {
    let mut store: Store = Store { limit: ceiling, ceiling, looked: Some(crate::frame::current()), ..Store::default() };
    for (id, hosted, bytes) in textures {
        store.tick += 1;
        let name = Name { path: id, index: id, first: 0 };
        store.insert_entry(
            name,
            Stored { hosted, key: [0; 14], users: 0, since: store.tick, bytes, seen: 0, hashes: None },
        );
        store.kept.insert(store.tick, name);
        store.kept_bytes += bytes;
    }
    let mut mips = MIPS.lock().unwrap_or_else(|e| e.into_inner());
    *mips = Some(Mips { store, ..Mips::default() });
}

/// Returns clones of the `ID3D12Resource`s currently kept in the process-wide
/// mip store, in kept order.
#[cfg(test)]
pub(crate) fn test_kept_resources() -> Vec<windows::Win32::Graphics::Direct3D12::ID3D12Resource> {
    let mips = MIPS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(m) = mips.as_ref() else { return Vec::new() };
    m.store.kept.values().filter_map(|name| m.store.by_name.get(name)?.hosted.test_resource()).collect()
}

/// Clears the process-wide mip store so no test textures outlive a test device.
#[cfg(test)]
pub(crate) fn test_clear_kept() {
    let mut mips = MIPS.lock().unwrap_or_else(|e| e.into_inner());
    *mips = None;
}

/// Hints for skipping the lock. Only MIPS publishes the store's contents.
#[derive(Default)]
struct SubmissionTrim {
    /// Latest title frame checked plus one, zero before the first submission.
    frame: AtomicU64,
    card_look: AtomicU64,
}

static SUBMISSION_TRIMMED: SubmissionTrim = SubmissionTrim {
    frame: AtomicU64::new(0),
    card_look: AtomicU64::new(0),
};

/// Check the store once per title frame and when either memory reading
/// changes. Same-frame releases use the last check without sampling.
pub(crate) fn submission() {
    let card_look = || crate::cardmem::room().0;
    submission_with(&SUBMISSION_TRIMMED, crate::frame::current(), card_look, sample_headroom, |sample| {
        trim_store_for_submission(&MIPS, &SUBMISSION_TRIMMED, sample, crate::frame::current, card_look, Store::trim);
    });
}

fn submission_with(
    trimmed: &SubmissionTrim,
    frame: u64,
    card_look: impl FnOnce() -> u64,
    sample_headroom: impl FnOnce() -> Option<Option<MemoryHeadroom>>,
    trim: impl FnOnce(Option<Option<MemoryHeadroom>>),
) {
    // A load can keep submitting for seconds without advancing the title frame.
    let sample = sample_headroom();
    if sample.is_some() || trimmed.frame.load(Relaxed) <= frame || trimmed.card_look.load(Relaxed) != card_look() {
        trim(sample);
    }
}

fn trim_store_for_submission(
    mips: &Mutex<Option<Mips>>,
    trimmed: &SubmissionTrim,
    sample: Option<Option<MemoryHeadroom>>,
    frame: impl FnOnce() -> u64,
    card_look: impl FnOnce() -> u64,
    trim: impl FnOnce(&mut Store),
) {
    let guard = {
        let _wait = larp_tracy::zone_fine!("mips: acquire store for submission");
        mips.lock().unwrap_or_else(|e| e.into_inner())
    };
    with_locked_mips(guard, |mips| {
        // Both the frame and the card reading can advance while waiting for MIPS.
        let checked = frame() + 1;
        let store = &mut mips.store;
        let card_changed = store.card_look != card_look();
        if card_changed {
            store.looked = None;
        }
        if let Some(reading) = sample {
            store.update_headroom(reading);
        }
        // A competing submission may have trimmed with the previous reading.
        let previous = trimmed.frame.load(Relaxed);
        if previous < checked || sample.is_some() || card_changed {
            let _zone = larp_tracy::zone_fine!("mips: trim retained textures for submission");
            trim(store);
            // The budget query itself can refresh the card. Remember precisely
            // the look it returned, never a later one published during the trim.
            trimmed.card_look.store(store.card_look, Relaxed);
            trimmed.frame.store(previous.max(checked), Relaxed);
        }
    });
}

#[test]
fn mip_submissions_in_the_same_title_frame_skip_rechecking_the_store() {
    let mips = Mutex::new(None);
    let trimmed = SubmissionTrim::default();
    let mut checks = 0;
    for frame in [0, 0, 0, 1, 1, 3, 2, 3] {
        trim_store_for_submission(&mips, &trimmed, None, || frame, || 0, |_| checks += 1);
    }
    assert_eq!(checks, 3);
}

#[test]
fn concurrent_mip_submissions_recheck_under_the_store_lock() {
    let mips = Mutex::new(None);
    let trimmed = SubmissionTrim::default();
    let frame = AtomicU64::new(0);
    let card_look = AtomicU64::new(0);
    let checks = AtomicU64::new(0);
    let ready = std::sync::Barrier::new(3);
    let wait = std::sync::Barrier::new(3);

    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                // Both callers miss the fast path in frame zero.
                assert!(trimmed.frame.load(Relaxed) <= frame.load(Relaxed));
                ready.wait();
                wait.wait();
                let current = || frame.load(Relaxed);
                let look = || card_look.load(Relaxed);
                trim_store_for_submission(&mips, &trimmed, None, current, look, |store| {
                    // The first budget query publishes its own new reading.
                    store.card_look = card_look.fetch_add(1, Relaxed) + 1;
                    checks.fetch_add(1, Relaxed);
                });
            });
        }
        ready.wait();
        frame.store(1, Relaxed);
        wait.wait();
    });

    assert_eq!(checks.load(Relaxed), 1);
    assert_eq!(trimmed.frame.load(Relaxed), 2);
    submission_with(&trimmed, 1, || 1, || None, |_| panic!("already checked this reading"));
}

#[cfg(test)]
mod kept_pressure_tests {
    use std::sync::Mutex;

    use super::{MemoryHeadroom, Mips, Name, Store, Stored, kept_limit, trim_kept_in};
    use crate::commit_pressure::CommitPressure::{self, Critical, Normal, Tight};
    use crate::texevents::Hosted;

    const GIB: u64 = 1 << 30;
    const MIB: u64 = 1 << 20;
    /// The frame of the store's last look: a trim in it keeps that look's
    /// limit (`Store::trim`), so only a pressure trim lowers it.
    const FRAME: u64 = 7;
    /// A texture the store shows: in use, never on the kept side.
    const SHOWN: u32 = 99;

    fn name(n: u32) -> Name {
        Name { path: n, index: n, first: 0 }
    }

    /// A store as a look this frame at a 7.5 GiB target left it, at no
    /// commit pressure (a ceiling of 320 MiB, [`kept_limit`]), with `kept`
    /// textures of 80 MiB kept (name 0 kept first), and one shown.
    fn store(kept: u32) -> Store {
        let (ceiling, _) = kept_limit(Some(7680 * MIB), None, false, None);
        assert_eq!(ceiling, 320 * MIB, "a twenty-fourth of the target");
        let mut s = Store { limit: ceiling, ceiling, looked: Some(FRAME), ..Store::default() };
        let stored = |users, since, bytes| Stored {
            hosted: Hosted::never_made(),
            key: [0; 14],
            users,
            since,
            bytes,
            seen: 0,
            hashes: None,
        };
        for n in 0..kept {
            s.tick += 1;
            s.insert_entry(name(n), stored(0, s.tick, 80 * MIB));
            s.kept.insert(s.tick, name(n));
            s.kept_bytes += 80 * MIB;
        }
        s.insert_entry(name(SHOWN), stored(1, 0, 0));
        s
    }

    fn handles(store: Store) -> Mutex<Option<Mips>> {
        Mutex::new(Some(Mips { store, ..Mips::default() }))
    }

    /// The names left in the store, kept and shown, in order.
    fn names(mips: &Mutex<Option<Mips>>) -> Vec<u32> {
        let mips = mips.lock().unwrap();
        let mut left: Vec<u32> = mips.as_ref().unwrap().store.by_name.keys().map(|n| n.path).collect();
        left.sort_unstable();
        left
    }

    fn with_store<R>(mips: &Mutex<Option<Mips>>, f: impl FnOnce(&Store) -> R) -> R {
        f(&mips.lock().unwrap().as_ref().unwrap().store)
    }

    #[test]
    fn a_rise_of_commit_pressure_halves_then_empties_the_kept_side_without_a_release() {
        let mips = handles(store(4));
        assert_eq!(with_store(&mips, |s| s.kept_bytes), 320 * MIB, "at its ceiling, nothing over");

        // Tight: half the ceiling, the two kept first dropped at once.
        trim_kept_in(&mips, Tight, FRAME);
        assert_eq!(with_store(&mips, |s| (s.limit, s.kept_bytes, s.kept.len())), (160 * MIB, 160 * MIB, 2));
        assert_eq!(names(&mips), [2, 3, SHOWN], "least recently kept first; the shown one stays");
        // Dropped textures leave as at any trim: counted going, of the frame.
        let going = |mips: &Mutex<Option<Mips>>| {
            with_store(mips, |s| s.going.iter().map(|g| (g.1, g.2)).collect::<Vec<_>>())
        };
        let gone = going(&mips);
        assert!(gone.iter().all(|&(at, _)| at == FRAME));
        assert_eq!(gone.iter().map(|g| g.1).sum::<u64>(), 160 * MIB);

        // Critical: nothing kept; the shown texture is not the kept side's.
        trim_kept_in(&mips, Critical, FRAME);
        assert_eq!(with_store(&mips, |s| (s.limit, s.kept_bytes, s.kept.len())), (0, 0, 0));
        assert_eq!(names(&mips), [SHOWN]);
        let gone = going(&mips);
        assert!(gone.iter().all(|&(at, _)| at == FRAME));
        assert_eq!(gone.iter().map(|g| g.1).sum::<u64>(), 320 * MIB);
    }

    #[test]
    fn normal_pressure_drops_nothing_and_a_fall_never_raises_the_limit() {
        // Positive control: the same store at no pressure keeps every texture.
        let mips = handles(store(4));
        trim_kept_in(&mips, Normal, FRAME);
        assert_eq!(with_store(&mips, |s| (s.limit, s.kept_bytes, s.going.len())), (320 * MIB, 320 * MIB, 0));
        assert_eq!(names(&mips), [0, 1, 2, 3, SHOWN]);

        // A level that falls back keeps the lowered limit until the next look.
        trim_kept_in(&mips, Critical, FRAME);
        trim_kept_in(&mips, Normal, FRAME);
        trim_kept_in(&mips, Tight, FRAME);
        assert_eq!(with_store(&mips, |s| s.limit), 0);
    }

    #[test]
    fn a_rise_with_nothing_kept_still_lowers_the_limit_and_makes_no_store() {
        // Nothing kept yet: a texture kept later this frame is held to the
        // lowered limit.
        let mips = handles(store(0));
        trim_kept_in(&mips, Tight, FRAME);
        assert_eq!(with_store(&mips, |s| (s.limit, s.kept_bytes)), (160 * MIB, 0));
        assert_eq!(names(&mips), [SHOWN]);
        // No handles yet: no store is made for the trim.
        let none = Mutex::new(None);
        trim_kept_in(&none, Critical, FRAME);
        assert!(none.lock().unwrap().is_none());
    }

    /// A store that keeps `kept` textures of 1 MiB each.
    fn small_ones(kept: u32) -> Store {
        let mut s = Store::default();
        for n in 0..kept {
            s.tick += 1;
            let hosted = Hosted::never_made();
            s.insert_entry(name(n), Stored { hosted, key: [0; 14], users: 0, since: s.tick, bytes: MIB, seen: 0, hashes: None });
            s.kept.insert(s.tick, name(n));
            s.kept_bytes += MIB;
        }
        s
    }

    /// A look by need in `frame`, at a card with a budget of 7000 MiB and `used` MiB in use, of
    /// them 1500 in the heaps, `taken` MiB of these by textures shown and kept.
    fn look_by_need(s: &mut Store, frame: u64, used: u64, taken: u64, cap: Option<u64>, pressure: CommitPressure) {
        let card = crate::cardmem::Figures { budget: 7000 * MIB, system: 7000 * MIB, used: used * MIB };
        // Blocks of 32 MiB, and nothing placed since the start.
        let reading = super::by_need::Reading { held: [1500 * MIB, taken * MIB], placed: 0, block: 32 * MIB };
        s.need.get_or_insert_default().reading = Some(reading);
        s.trim_with_pressure(
            frame,
            pressure,
            || (Some(card), cap, 1),
            || 0,
            || Some([1500 * MIB, taken * MIB]),
            |store, why| {
                assert_eq!(why, if pressure == Normal && cap.is_none() { crate::cardmem::KeptDrop::Target } else { crate::cardmem::KeptDrop::Ceiling });
                store.drop_oldest(frame, why)
            },
        );
    }

    #[test]
    fn by_need_keeps_past_the_fixed_ceiling_and_drops_only_what_does_not_fit() {
        // The others hold 5000 of a target of 6781.25: 1781.25 for the heaps, an eighth of it free.
        const SHARE: u64 = (7000 * MIB - 7000 * MIB / 32) - 5000 * MIB;
        const FITS: u64 = SHARE - SHARE / 8;
        let mut s = small_ones(800);
        look_by_need(&mut s, FRAME + 1, 6500, 1400, None, Normal);
        assert_eq!(s.kept.len(), 800, "the fixed ceiling is 282 MiB and its reserve 437");
        assert_eq!(s.limit, FITS - 600 * MIB);

        // 300 MiB more are shown: only what is too much goes.
        look_by_need(&mut s, FRAME + 2, 6500, 1700, None, Normal);
        assert_eq!(s.limit, FITS - 900 * MIB);
        assert_eq!(s.kept.len() as u64, (FITS - 900 * MIB) / MIB);
        assert_eq!(s.pressure_need, 0);
    }

    #[test]
    fn by_need_yields_to_commit_pressure_to_a_cap_and_past_the_budget() {
        let mut s = small_ones(800);
        look_by_need(&mut s, FRAME + 1, 6500, 1400, None, Tight);
        assert_eq!((s.limit, s.kept_bytes), (s.ceiling / 2, s.ceiling / 2 / MIB * MIB), "half when tight");
        look_by_need(&mut s, FRAME + 2, 6500, 1400, None, Critical);
        assert_eq!((s.limit, s.kept.len()), (0, 0), "none when critical");

        let mut s = small_ones(300);
        look_by_need(&mut s, FRAME + 1, 6500, 1400, Some(200 * MIB), Normal);
        assert_eq!((s.by_need, s.limit), (false, 200 * MIB), "LARP_KEPT_MIPS_MB wins");

        // Past the budget the fixed rule holds: its ceiling is a twenty-fourth of the target.
        let mut s = small_ones(0);
        look_by_need(&mut s, FRAME + 1, 7001, 1400, None, Normal);
        assert!(!s.by_need);
        assert_eq!(s.limit, (7000 * MIB - 7000 * MIB / 32) / 24);
        assert_ne!(s.pressure_need, 0);
    }

    #[test]
    fn commit_pressure_composes_with_high_tier_ceiling_and_card_pressure_deficit() {
        let large_card = crate::cardmem::Figures { budget: 24 * GIB, system: 24 * GIB, used: 0 };
        let healthy = Some(MemoryHeadroom {
            total_ram: 32 * GIB,
            avail_ram: 12 * GIB,
            commit_headroom: Some(4 * GIB),
        });
        let mut s = Store { headroom: healthy, ..Store::default() };
        let stored = |since, bytes| Stored {
            hosted: Hosted::never_made(),
            key: [0; 14],
            users: 0,
            since,
            bytes,
            seen: 0,
            hashes: None,
        };
        for n in 0..4 {
            s.tick += 1;
            s.insert_entry(name(n), stored(s.tick, 512 * MIB));
            s.kept.insert(s.tick, name(n));
            s.kept_bytes += 512 * MIB;
        }
        // A normal-pressure look grants the 2048 MiB high tier and keeps all 4 textures.
        s.trim_with_pressure(
            FRAME,
            Normal,
            || (Some(large_card), None, 1),
            || 0,
            || Some([0, 0]),
            |store, why| store.drop_oldest(FRAME, why),
        );
        assert_eq!((s.ceiling, s.limit, s.high_tier, s.kept_bytes), (2048 * MIB, 2048 * MIB, true, 2048 * MIB));

        // A mid-frame Tight rise halves the high-tier ceiling to 1024 MiB and
        // credits the dropped bytes against any cached card-pressure deficit.
        s.pressure_need = 768 * MIB;
        s.trim_for_commit_pressure(Tight, FRAME);
        assert_eq!((s.ceiling, s.limit, s.kept_bytes, s.pressure_need), (2048 * MIB, 1024 * MIB, 1024 * MIB, 0));

        // A fresh look on the next frame under Tight still sees the halved ceiling.
        s.trim_with_pressure(
            FRAME + 1,
            Tight,
            || (Some(large_card), None, 1),
            || 0,
            || Some([0, 0]),
            |store, why| store.drop_oldest(FRAME + 1, why),
        );
        assert_eq!((s.ceiling, s.limit, s.high_tier, s.kept_bytes), (2048 * MIB, 1024 * MIB, true, 1024 * MIB));

        // Critical on the next frame empties the kept side even with the high tier active.
        s.trim_with_pressure(
            FRAME + 2,
            Critical,
            || (Some(large_card), None, 1),
            || 0,
            || Some([0, 0]),
            |store, why| store.drop_oldest(FRAME + 2, why),
        );
        assert_eq!((s.ceiling, s.limit, s.high_tier, s.kept_bytes), (2048 * MIB, 0, true, 0));
    }
}

/// Diagnostics builds with `LARP_KEPT_CHECK=1` (read once): a change
/// answered from the store is still read and detiled as before, and the
/// hash of each piece it detiles is compared with the hash of what filled
/// the found texture there ([`Stored::hashes`], made at its fill and
/// carried through the card copies of the levels a change keeps). The
/// found texture is the one shown all the same.
fn kept_check() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("LARP_KEPT_CHECK").is_some_and(|v| v.to_str().is_some_and(|s| s.trim() == "1")))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

/// How many differences [`compare`] says, each with its piece.
const DIFFERENCES_SAID: u64 = 8;
static DIFFERENCES: AtomicU64 = AtomicU64::new(0);

/// The pieces a read for the check detiled (`hashes`) against what filled
/// the found texture: counted compared and different, the first few said.
fn compare(check: &Check, handle: u64, hashes: &[((u32, u32), u64)]) {
    for &((level, slice), hash) in hashes {
        let Some(&(expected, kind, shifted)) = check.expected.as_ref().and_then(|e| e.get(&(level, slice))) else {
            add(CHECK_UNCOMPARED, 1);
            continue;
        };
        add(CHECK_COMPARED, 1);
        if expected == hash {
            continue;
        }
        add(CHECK_DIFFERENT, 1);
        let what = || {
            format!(
                "{:?}: level {level} slice {slice} read by handle {handle:#x} ({:?}, shifted {}) differs from what filled \
                 the found texture there (read by a handle {kind:?}, shifted {shifted})",
                check.name, check.kind, check.shifted
            )
        };
        if DIFFERENCES.fetch_add(1, Relaxed) < DIFFERENCES_SAID {
            tracing::debug!("kept mip textures: the check: {}", what());
        }
        premise(KEPT_DIFFERENT, what);
    }
}

// ---------------------------------------------------------------------------
// Loaded handles.

/// A loaded texture at its place (`tex_init_loaded_q`, replaced whole in
/// the front end): what [`hand_out_loaded`] takes.
#[derive(Clone, Copy, Debug)]
pub struct Loaded {
    /// The title's texture object (its address: a name for the
    /// diagnostics).
    pub texture: usize,
    /// The console description as it stands when the title creates the
    /// texture's resource (the level count cut to what its bytes hold).
    pub desc: [u32; 14],
    /// The texture's bytes in title memory, whole there (a resource's
    /// chunks are read before its place), and their size.
    pub memory: usize,
    pub size: u64,
    /// Maximum prefix the title's CPU row reader can address for this width.
    pub row_prefix_len: usize,
}

// Keep the last image across promotions: level_image cannot read the
// texture while an object owns it. Rebuild each image independently when idle.
struct Snapshot {
    bytes: Arc<[u8]>,
    stale: bool,
}

/// A loaded handle's own part of its record.
struct Loading {
    /// The texture's memory field names the handle ([`field_names`]), and
    /// whether the front end has said so once (before that the handle lives
    /// whatever names it: the title is creating its resource).
    field: bool,
    told: bool,
    /// The layer's resource objects at the handle that live
    /// (`crate::resource` `at_handle`).
    objects: u32,
    /// Original bytes, including tile padding that no GPU readback can supply.
    /// Eligible only as a stale fallback once an object can change the texture.
    row_prefix: Option<Arc<[u8]>>,
    ramp: Option<Snapshot>,
    rebuilt_rows: Option<Snapshot>,
    /// Detect a promotion and release during an unlocked readback.
    object_epoch: u64,
    /// Its upload while the drain has not sent it ([`sent`]): where
    /// [`level_image`] reads its levels; and whether the drain has sent its
    /// upload and exchange (its texture is in its resting state from then).
    unsent: Option<Unsent>,
    sent: bool,
}

impl Loading {
    fn promoted(&mut self) {
        // Even a read-only initial layout can transition to a write.
        if let Some(prefix) = self.row_prefix.take()
            && self.rebuilt_rows.as_ref().is_none_or(|old| old.bytes.len() < prefix.len())
        {
            self.rebuilt_rows = Some(Snapshot { bytes: prefix, stale: true });
        } else if let Some(s) = &mut self.rebuilt_rows {
            s.stale = true;
        }
        if let Some(s) = &mut self.ramp {
            s.stale = true;
        }
        self.object_epoch = self.object_epoch.wrapping_add(1);
    }

    fn can_cache(&self, epoch: u64) -> bool {
        self.objects == 0 && self.object_epoch == epoch
    }
}

/// A loaded handle's upload memory, kept until its upload is on the queue.
struct Unsent {
    /// Keeps the memory mapped.
    buffer: ID3D12Resource,
    /// The mapping's start: the footprints' offsets are from there.
    base: *const u8,
    copies: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    _pin: Option<crate::staging::Pin>,
}
// SAFETY: detiling finishes before publication. The upload allocation is
// dedicated or kept alive in its arena by `_pin` until `Unsent` (and any
// `Got::Upload` cloned from it) drops, and the card only reads it.
unsafe impl Send for Unsent {}

thread_local! {
    /// The loaded textures handed out on this thread since its last place
    /// ended ([`placed_pages`]): handle, memory, bytes.
    static NOTES: std::cell::RefCell<Vec<(u64, usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(feature = "diagnostics")]
mod loaded_detile_probe;

/// A handle for loaded texture `l`, its texture complete at once: the bytes
/// at `l.memory` are detiled here, on the calling thread, into upload
/// memory by the full layout of `l.desc` (the levels and places the texture
/// events take for the description, `crate::texevents::handle_shape`), and
/// their upload is queued for the next submission's drain; the handle shows
/// that texture from now on, and its level set never changes. The texture
/// rests in the shader-read and copy-source states
/// (`crate::texevents::Hosted::for_loaded`). Its range is noted for this
/// thread's place ([`placed_pages`]). Never 0.
pub fn hand_out_loaded(l: &Loaded) -> u64 {
    let _zone = larp_tracy::zone!("mips: a loaded texture handed out");
    add(LOADED_HANDED, 1);
    let key = crate::resource::placed_desc_key(&l.desc);
    let shape = crate::texevents::handle_shape(&key, 0);
    let hosted = shape.as_deref().and_then(Hosted::for_loaded);
    let texture = l.texture;
    let bytes: &[u8] = if l.memory == 0 || l.size == 0 {
        &[]
    } else {
        // SAFETY: the title's storage read filled this range before placement.
        unsafe { std::slice::from_raw_parts(l.memory as *const u8, l.size as usize) }
    };
    #[cfg(feature = "diagnostics")]
    let observe_detile = crate::cardzones::times();
    let prefix_len = l.row_prefix_len.min(bytes.len());
    let row_prefix = (prefix_len != 0).then(|| Arc::from(&bytes[..prefix_len]));
    let range = Range {
        kind: Kind::Whole,
        texinfo: l.texture,
        class: 0,
        desc: l.desc,
        first: 0,
        size: l.size,
        cpu_read: false,
        shifted: false,
        content: None,
    };
    let mut record = Record {
        range,
        key,
        shown: None,
        shown_name: None,
        shown_whole: false,
        shown_hashes: None,
        target: 0,
        changes: VecDeque::new(),
        next_change: 0,
        short: false,
        again_failed: 0,
        cpu_slices: BTreeMap::new(),
        cpu_image: None,
        loaded: Some(Box::new(Loading {
            field: false,
            told: false,
            objects: 0,
            row_prefix,
            ramp: None,
            rebuilt_rows: None,
            object_epoch: 0,
            unsent: None,
            sent: false,
        })),
    };
    let mut ops = Vec::new();
    match (&shape, &hosted) {
        (Some(shape), Some(hosted)) if !bytes.is_empty() => {
            let mips = shape.layout().desc.mips;
            let d = detile(shape, hosted, (0, mips), 0, bytes, false, None, LOADED_BYTES, false);
            let layout = shape.layout();
            let slices = if layout.desc.dimension == larp_formats::texture::Dimension::Tex3d { 1 } else { layout.slices };
            let missing = (mips * slices) as usize - d.done.len().min((mips * slices) as usize);
            #[cfg(feature = "diagnostics")]
            if observe_detile {
                loaded_detile_probe::attempt(d.upload.is_some(), d.misplaced || missing > 0, d.done.len());
            }
            if d.misplaced || missing > 0 {
                premise(PLACE, || {
                    format!(
                        "loaded texture {texture:#x}: {missing} of its (level, slice) pieces are not in its {:#x} bytes \
                         where the layout puts them (size {:#x}): not uploaded",
                        l.size, layout.size
                    )
                });
            }
            if let Some(Op::Upload { buffer, copies, pin, .. }) = &d.upload
                && let Some(loading) = record.loaded.as_mut()
            {
                loading.unsent = Some(Unsent {
                    buffer: buffer.clone(),
                    base: d.base,
                    copies: copies.clone(),
                    _pin: pin.clone(),
                });
            }
            ops.extend(d.upload);
            ops.push(Op::Shows { handle: 0, hosted: hosted.clone() });
            record.shown = Some((0, shape.clone(), hosted.clone()));
        }
        _ => {
            #[cfg(feature = "diagnostics")]
            if observe_detile {
                loaded_detile_probe::not_attempted(bytes.is_empty());
            }
            premise(PLACE, || {
                format!(
                    "the layout library knows no console layout of loaded texture {texture:#x}'s description, or it has \
                     no bytes: it is not uploaded"
                )
            });
        }
    }
    let handle = with_mips(|m| {
        let handle = insert(m, record);
        if handle == HANDLE {
            return handle;
        }
        // The entry and the ops under the queue's lock, as at a change's
        // completion: a drain takes both or neither.
        if let (Some(shape), Some(hosted)) = (&shape, &hosted)
            && let Some(Op::Shows { handle: h, .. }) = ops.last_mut()
        {
            *h = handle;
            let mut queued = OPS.lock().unwrap_or_else(|e| e.into_inner());
            crate::texevents::handle_shows(handle, key, 0, shape.clone(), hosted.clone());
            put(&mut queued, ops);
        }
        handle
    });
    if handle != HANDLE {
        NOTES.with(|n| n.borrow_mut().push((handle, l.memory, l.size as usize)));
    }
    handle
}

/// Whether `handle` is a loaded handle that lives.
pub fn is_loaded(handle: u64) -> bool {
    with_mips(|m| record(m, handle).is_ok_and(|r| r.loaded.is_some()))
}

/// Share a loaded texture's plain colour ramp. Build it outside the lock,
/// caching only if no resource object intervened.
pub fn ramp_image(handle: u64, build: impl FnOnce() -> Option<Arc<[u8]>>) -> Option<Arc<[u8]>> {
    let (cached, epoch) = with_mips(|m| {
        let l = record(m, handle).ok()?.loaded.as_ref()?;
        let cached = l.ramp.as_ref().filter(|s| !s.stale || l.objects > 0).map(|s| s.bytes.clone());
        Some((cached, l.object_epoch))
    })?;
    if cached.is_some() {
        return cached;
    }
    let Some(image) = build() else {
        let fallback = with_mips(|m| {
            let l = record(m, handle).ok()?.loaded.as_ref()?;
            l.ramp.as_ref().map(|s| s.bytes.clone())
        })?;
        premise(NOT_READ, || format!("using retained colour ramp for loaded handle {handle:#x} after readback failed"));
        return Some(fallback);
    };
    with_mips(|m| {
        let l = record(m, handle).ok()?.loaded.as_mut()?;
        if !l.can_cache(epoch) {
            return Some(image);
        }
        if let Some(old) = l.ramp.as_ref().filter(|s| !s.stale) {
            return Some(old.bytes.clone());
        }
        l.ramp = Some(Snapshot { bytes: image.clone(), stale: false });
        Some(image)
    })
}

/// Whether the texture's memory field names loaded handle `handle`: true
/// when `tex_create_d3d_resource` has returned and kept it there, false
/// when it has not (it kept 0, or took a committed way) and from the
/// replaced `tex_release`. The handle is released when neither the field
/// nor an object of the layer's names it any more; one that nothing names
/// when the front end first says is counted. Idempotent; a handle of the
/// other kind, or one not known, is left alone.
pub fn field_names(handle: u64, names: bool) {
    set_field(handle, names, None);
}

/// Clear a field lost during promotion only for its original texture.
/// A different texture can refer to the same resource object.
pub fn promoted_released(handle: u64, texture: usize) {
    set_field(handle, false, Some(texture));
}

fn set_field(handle: u64, names: bool, owner: Option<usize>) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        if owner.is_some_and(|texture| texture != r.range.texinfo) {
            return;
        }
        let Some(l) = r.loaded.as_mut() else { return };
        let first = !l.told;
        l.told = true;
        l.field = names;
        if l.field || l.objects > 0 {
            return;
        }
        if first {
            add(UNNAMED, 1);
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

/// The answer to an object asked for at a handle (`crate::resource`
/// `create_at_address`, device method 0x428).
pub(crate) enum AtHandle {
    /// A mip handle, or one not known: success with no object, as before.
    Mip,
    /// A loaded handle: an object whose texture is this one, in this
    /// resting state (a host resource state).
    Loaded(ID3D12Resource, u32),
    /// A loaded handle with no texture to show (said): an object with no host
    /// copy, as any other texture object whose texture the host refuses.
    Bare,
}

/// An object of description `words` in initial layout `layout` (the title's
/// barrier layout) asked for at `handle`. At a loaded handle the object
/// names the handle from here until [`object_gone`], with a texture or
/// without ([`AtHandle::Bare`]).
pub(crate) fn object_asked(handle: u64, words: &[u32; 14], layout: u32) -> AtHandle {
    let named = |r: &mut Record| {
        if let Some(l) = r.loaded.as_mut() {
            l.objects += 1;
            l.object_epoch = l.object_epoch.wrapping_add(1);
        }
    };
    let hosted = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                add(OBJECTS_ASKED, 1);
                premise(kind, || format!("a resource object asked for at {handle:#x}"));
                return Err(AtHandle::Mip);
            }
        };
        if r.loaded.is_none() {
            add(OBJECTS_ASKED, 1);
            return Err(AtHandle::Mip);
        }
        let texinfo = r.range.texinfo;
        // The description's layout word (11) names how the memory at the
        // address is tiled. The title leaves it 0 where the place named
        // one, in the place's own tracked path (`tex_create_d3d_resource`,
        // its description made with no swizzle allowed, 0x14193E066) and in
        // the promotion of a placed texture
        // (`tex_ensure_d3d_resource_at_address` 0x1456F7FC0): the object is
        // of the same texels, which the handle's texture holds detiled, so
        // a 0 there is the handle's own.
        let mut asked = crate::resource::placed_desc_key(words);
        if asked[11] == 0 {
            asked[11] = r.key[11];
        }
        if asked != r.key {
            premise(OTHER_DESC, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) with description \
                     {words:x?}, not the handle's {:x?}: given one with no host copy",
                    r.key
                )
            });
            named(r);
            return Err(AtHandle::Bare);
        }
        // The title's barrier layouts that write: render target, unordered access,
        // depth write, copy and resolve destination, and the queue-specific
        // unordered access and copy destination ones.
        const WRITES: [u32; 9] = [2, 3, 4, 8, 10, 20, 23, 26, 29];
        if WRITES.contains(&layout) {
            premise(LAYOUT, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x} (texture {texinfo:#x}) in layout {layout}, \
                     which writes"
                )
            });
        }
        let Some((_, _, hosted)) = r.shown.clone() else {
            premise(PLACE, || {
                format!("a resource object asked for at loaded handle {handle:#x}, which has no texture: given one with no host copy")
            });
            named(r);
            return Err(AtHandle::Bare);
        };
        named(r);
        Ok(hosted)
    });
    let hosted = match hosted {
        Ok(hosted) => hosted,
        Err(answer) => return answer,
    };
    // Made outside the handles' lock (the object names the handle already,
    // so it lives meanwhile).
    match hosted.texture(crate::texevents::Maker::Slot) {
        Some(texture) => {
            // The reference acquired above pins the record. Discard the
            // original placement before publishing the object.
            with_mips(|m| {
                if let Ok(r) = record(m, handle)
                    && let Some(l) = r.loaded.as_mut()
                {
                    l.promoted();
                }
            });
            add(OBJECTS_MADE, 1);
            AtHandle::Loaded(texture.clone(), hosted.rest().0 as u32)
        }
        None => {
            premise(PLACE, || {
                format!(
                    "a resource object asked for at loaded handle {handle:#x}, whose texture the host did not make: given \
                     one with no host copy"
                )
            });
            AtHandle::Bare
        }
    }
}

/// The layer's object at loaded handle `handle` is gone (the title's last
/// Release landed, or it was never handed out): it names the handle no
/// more.
pub(crate) fn object_gone(handle: u64) {
    with_mips(|m| {
        let Ok(r) = record(m, handle) else { return };
        let Some(l) = r.loaded.as_mut() else { return };
        l.objects = l.objects.saturating_sub(1);
        if !l.told || l.field || l.objects > 0 {
            return;
        }
        add(LOADED_RELEASED, 1);
        free(m, handle);
    });
}

/// The title mapped the layer's object at loaded handle `handle`: it is
/// given the handle, which faults where it is used as an address.
pub(crate) fn object_mapped(handle: u64) {
    premise(MAPPED, || format!("the resource object at loaded handle {handle:#x} was mapped: given the handle"));
}

/// A texture view (`view`) or object of the title's, of description `desc`,
/// at `address` in the streaming arena. A resource's texture there is a
/// loaded texture, at its handle; the title's kind-3 external allocations
/// are in the arena too and hold textures of their own at their address
/// (the video planes, the composed sets, the render targets made in them),
/// which no place
/// covers. So the premise is broken by a texture in a resource's physical
/// chunk: one already placed (a streamed final range,
/// `crate::streamed::placed`), or one this thread's place is making, which
/// is known only at its end ([`placed_arena_textures`]): the texture is
/// noted for this thread until then.
pub(crate) fn arena_texture(address: u64, view: bool, desc: &[u32; 14]) {
    if crate::finals::in_class(crate::finals::Class::Streamed, address as usize) {
        in_chunk(address, view, desc);
        return;
    }
    ARENA_NOTES.with(|n| {
        let mut n = n.borrow_mut();
        if n.len() == ARENA_NOTED {
            n.pop_front();
        }
        n.push_back((address, view, *desc));
    });
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's physical chunks): the arena textures noted on this thread
/// since its last place that lie in one of them break the premise; the
/// notes go, whatever they were.
pub(crate) fn placed_arena_textures(chunks: &[(usize, usize)]) {
    let notes = ARENA_NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    for (address, view, desc) in notes {
        let at = address as usize;
        if chunks.iter().any(|&(c, n)| at >= c && at - c < n) {
            in_chunk(address, view, &desc);
        }
    }
}

/// A texture of the title's in a resource's chunk ([`arena_texture`]).
/// Beside the premise's count, each kind and description is said the first
/// time it is seen, so a run names what the title makes there (the first
/// [`ARENA_SAID`] of them).
fn in_chunk(address: u64, view: bool, desc: &[u32; 14]) {
    let kind = if view { "view" } else { "object" };
    premise(ARENA, || format!("a texture {kind} at {address:#x}, in a resource's chunk, of description {desc:x?}"));
    let mut seen = ARENA_SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < ARENA_SAID && seen.insert((view, *desc)) {
        tracing::debug!(
            "mip handles: a texture {kind} in a resource's chunk of a description not seen there before \
             (number {} of at most {ARENA_SAID} said): at {address:#x}, description {desc:x?}",
            seen.len()
        );
    }
}

/// How many distinct textures in a resource's chunk [`in_chunk`] says.
const ARENA_SAID: usize = 64;
static ARENA_SEEN: Mutex<BTreeSet<(bool, [u32; 14])>> = Mutex::new(BTreeSet::new());

/// The arena textures a thread notes at most until its next place ends:
/// the oldest go first (a thread that never places, a view writer, holds
/// no more).
const ARENA_NOTED: usize = 256;

thread_local! {
    /// The arena textures not in a placed chunk made on this thread since
    /// its last place ended ([`arena_texture`]): address, view, description.
    static ARENA_NOTES: std::cell::RefCell<VecDeque<(u64, bool, [u32; 14])>> =
        const { std::cell::RefCell::new(VecDeque::new()) };
}

/// The drain sent the uploads queued ahead of `handle`'s exchange
/// (`Host::mips_send`, after its list is on the graphics queue): a loaded
/// handle's levels are read on the card from here on ([`level_image`]),
/// and its upload memory goes.
pub(crate) fn sent(handles: &[u64]) {
    if handles.is_empty() {
        return;
    }
    // Submission has already put these uploads on the queue. Mark the
    // batch synchronously under one handle lock, in original order.
    with_mips(|m| mark_sent(m, handles));
}

fn mark_sent(m: &mut Mips, handles: &[u64]) {
    for &handle in handles {
        if let Ok(r) = record(m, handle)
            && let Some(l) = r.loaded.as_mut()
        {
            l.unsent = None;
            l.sent = true;
        }
    }
}

/// A reader's plain image of title level `level` of loaded handle
/// `handle`'s texture: tight rows (of blocks), slices in order. From its
/// upload memory while the drain has not sent its upload; else copied on
/// the card into a read-back buffer by a list of the layer's own on the
/// graphics queue, behind the upload, with a fence of its own, which this
/// thread waits for (`Host::read_now`). The texture is in its resting
/// state, which a copy reads, as no list moves a texture with no object.
/// None, with the premise said: not a live loaded handle, a texture with a
/// resource object (its state is the title's lists'), a level not held.
pub fn level_image(handle: u64, level: u32) -> Option<CpuImage> {
    let _zone = larp_tracy::zone!("mips: a loaded level's image");
    enum Got {
        Upload(ID3D12Resource, *const u8, Option<crate::staging::Pin>, Plan),
        Card(Arc<Hosted>, Plan),
    }
    let got = with_mips(|m| {
        let r = match record(m, handle) {
            Ok(r) => r,
            Err(kind) => {
                premise(kind, || format!("level_image({handle:#x}, {level})"));
                return None;
            }
        };
        let texinfo = r.range.texinfo;
        let Some(l) = r.loaded.as_ref() else {
            premise(OTHER_KIND, || format!("level_image({handle:#x}, {level}) of a mip handle"));
            return None;
        };
        if l.objects > 0 {
            premise(READ_OBJECT, || {
                format!("level {level} of loaded texture {texinfo:#x} (handle {handle:#x}) asked for: it has a resource object")
            });
            return None;
        }
        let Some((_, shape, hosted)) = r.shown.clone() else {
            premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it has no texture"));
            return None;
        };
        let Some(mut plan) = plan(&shape, &hosted, level) else {
            premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it does not hold it"));
            return None;
        };
        match &l.unsent {
            Some(u) => {
                if let Err(sub) = upload_footprints(&mut plan.parts, &u.copies) {
                    premise(NOT_READ, || {
                        format!("level {level} of loaded handle {handle:#x} asked for: subresource {sub} was not detiled")
                    });
                    return None;
                }
                Some(Got::Upload(u.buffer.clone(), u.base, u._pin.clone(), plan))
            }
            None if l.sent => Some(Got::Card(hosted, plan)),
            None => {
                premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} asked for: it had no upload memory"));
                None
            }
        }
    })?;
    let (hosted, plan) = match got {
        Got::Upload(buffer, base, pin, plan) => {
            // SAFETY: the cloned resource and pin keep the mapping and arena
            // cut alive even if the handle is sent or released. The footprints
            // name an immutable upload cut; the drain can read it concurrently.
            let bytes = unsafe { tight_upload(base, &plan.parts, plan.rows, plan.row_bytes) };
            drop((buffer, pin));
            add(IMAGES_UPLOAD, 1);
            return Some(plan.image(bytes));
        }
        Got::Card(hosted, plan) => (hosted, plan),
    };
    let began = std::time::Instant::now();
    let read = crate::host::host().zip(hosted.made()).and_then(|(host, texture)| {
        host.read_now(texture, &plan.parts, plan.total, |bytes| {
            // SAFETY: read_now waited for this plan's copies. Only the
            // initialized row bytes of each footprint are read, never padding.
            unsafe { tight(bytes.as_ptr().cast(), &plan.parts, plan.rows, plan.row_bytes) }
        })
    });
    add(WAIT_US, began.elapsed().as_micros() as u64);
    let Some(bytes) = read else {
        premise(NOT_READ, || format!("level {level} of loaded handle {handle:#x} could not be read back from the card"));
        return None;
    };
    add(IMAGES_CARD, 1);
    Some(plan.image(bytes))
}

fn covering_prefix(bytes: &Option<Arc<[u8]>>, len: usize, size: u64) -> Option<Arc<[u8]>> {
    bytes.as_ref().filter(|bytes| bytes.len() >= len.min(size as usize)).cloned()
}

fn covering_snapshot(snapshot: &Option<Snapshot>, len: usize, size: u64, allow_stale: bool) -> Option<Arc<[u8]>> {
    snapshot
        .as_ref()
        .filter(|s| (!s.stale || allow_stale) && s.bytes.len() >= len.min(size as usize))
        .map(|s| s.bytes.clone())
}

/// Share the original row prefix if it covers the request (or the entire
/// placement, for a short texture). A resource object permanently invalidates
/// this snapshot even after its last Release. Readers keep their own reference.
pub fn placed_row_prefix(handle: u64, len: usize) -> Option<Arc<[u8]>> {
    with_mips(|m| {
        let r = record(m, handle).ok()?;
        covering_prefix(&r.loaded.as_ref()?.row_prefix, len, r.range.size)
    })
}

/// Prefer original placement bytes, then the longest rebuilt prefix
/// available. Use stale bytes while an object owns the texture or if readback fails.
pub fn row_memory(handle: u64, len: usize) -> Option<Arc<[u8]>> {
    row_memory_with(handle, len, || memory_start(handle, len))
}

fn row_memory_with(handle: u64, len: usize, build: impl FnOnce() -> Option<Vec<u8>>) -> Option<Arc<[u8]>> {
    let (cached, epoch) = with_mips(|m| {
        let r = record(m, handle).ok()?;
        let l = r.loaded.as_ref()?;
        let cached = covering_prefix(&l.row_prefix, len, r.range.size)
            .or_else(|| covering_snapshot(&l.rebuilt_rows, len, r.range.size, l.objects > 0));
        Some((cached, l.object_epoch))
    })?;
    if cached.is_some() {
        return cached;
    }
    let Some(bytes) = build() else {
        let fallback = with_mips(|m| {
            let r = record(m, handle).ok()?;
            let l = r.loaded.as_ref()?;
            covering_snapshot(&l.rebuilt_rows, len, r.range.size, true)
        })?;
        premise(NOT_READ, || format!("using retained rows for loaded handle {handle:#x} after readback failed"));
        return Some(fallback);
    };
    let bytes: Arc<[u8]> = bytes.into();
    with_mips(|m| {
        if let Ok(r) = record(m, handle)
            && let Some(l) = r.loaded.as_mut()
            && l.can_cache(epoch)
            && l.rebuilt_rows.as_ref().is_none_or(|old| old.stale || old.bytes.len() < bytes.len())
        {
            l.rebuilt_rows = Some(Snapshot { bytes: bytes.clone(), stale: false });
        }
    });
    Some(bytes)
}

// Layout::tile checks bytes_from even for a short prefix. Slice zero
// starts earliest, and bytes_from includes all subsequent levels.
fn prefix_storage(layout: &larp_formats::texture::Layout, len: usize) -> Vec<u8> {
    let needed = layout.mips.iter().position(|m| m.offset < len as u64)
        .map_or(0, |first| layout.bytes_from(first as u32) as usize);
    vec![0; len.max(needed)]
}

/// The first `len` bytes of loaded handle `handle`'s memory as the title
/// placed them (fewer where the texture is smaller), for title code that
/// reads a texture's memory itself, with no layout object (`apps/larp`
/// `mips.rs` `rows_from_memory`): the plain images ([`level_image`]) of the
/// levels that begin there, each put back by the layout the bytes came in
/// (`larp_formats::texture::Layout::tile`). What the layout leaves
/// between levels is zero. None, with the premise said: not a live loaded
/// handle, a level's image not to be had, a layout with no address for an
/// element.
pub fn memory_start(handle: u64, len: usize) -> Option<Vec<u8>> {
    let _zone = larp_tracy::zone!("mips: a loaded texture's memory rebuilt");
    let layout = with_mips(|m| match record(m, handle) {
        Ok(r) if r.loaded.is_some() => r.shown.as_ref().map(|(_, shape, _)| shape.layout().clone()),
        _ => None,
    });
    let Some(layout) = layout else {
        premise(NOT_READ, || format!("the memory of loaded handle {handle:#x} asked for: it has no texture"));
        return None;
    };
    let len = len.min(layout.size as usize);
    let three_d = layout.desc.dimension == larp_formats::texture::Dimension::Tex3d;
    let slices = if three_d { 1 } else { layout.slices };
    let mut tiled = prefix_storage(&layout, len);
    for level in 0..layout.desc.mips.min(layout.mips.len() as u32) {
        let mut image = None;
        for slice in 0..slices {
            if place(&layout, level, slice).0 >= len as u64 {
                continue;
            }
            if image.is_none() {
                image = Some(level_image(handle, level)?);
            }
            let i = image.as_ref()?;
            let slice_bytes = i.row_bytes as usize * i.rows as usize;
            let rows = if three_d { i.bytes.get(..) } else { i.bytes.get(slice as usize * slice_bytes..) };
            let put = rows.map(|rows| layout.tile(&mut tiled, level, slice, rows, i.row_bytes as usize, slice_bytes));
            if !matches!(put, Some(Ok(()))) {
                premise(NOT_READ, || {
                    format!("the memory of loaded handle {handle:#x} asked for: level {level} of slice {slice} is not put back by its layout ({put:?})")
                });
                return None;
            }
        }
    }
    tiled.truncate(len);
    Some(tiled)
}

/// A level's subresources, one per slice, and their footprints packed in a
/// read-back buffer of `total` bytes; the rows of each depth slice of a
/// subresource and the bytes of a row with no padding; the level's size.
struct Plan {
    parts: Vec<(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)>,
    total: u64,
    rows: u32,
    row_bytes: u32,
    width: u32,
    height: u32,
    depth: u32,
}

impl Plan {
    fn image(&self, bytes: Vec<u8>) -> CpuImage {
        CpuImage {
            bytes: bytes.into(),
            width: self.width,
            height: self.height,
            depth: self.depth,
            row_bytes: self.row_bytes,
            rows: self.rows,
        }
    }
}

/// The [`Plan`] of title level `level` of `hosted` (of `shape`).
fn plan(shape: &Shape, hosted: &Hosted, level: u32) -> Option<Plan> {
    let host = crate::host::host()?;
    let d = hosted.desc();
    let three_d = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D;
    let slices = if three_d { 1 } else { u32::from(d.DepthOrArraySize).max(1) };
    let (base, _) = shape.levels();
    let mut parts = Vec::with_capacity(slices as usize);
    let (mut total, mut rows, mut row_bytes) = (0u64, 0u32, 0u64);
    for slice in 0..slices {
        let sub = subresource(shape, hosted, level, slice)?;
        let mut f = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0u64;
        total = total.next_multiple_of(PLACEMENT);
        // SAFETY: outputs for one subresource.
        unsafe {
            host.device.GetCopyableFootprints(d, sub, 1, total, Some(&mut f), Some(&mut rows), Some(&mut row_bytes), Some(&mut bytes));
        }
        if bytes == u64::MAX || bytes == 0 {
            return None;
        }
        total += bytes;
        parts.push((sub, f));
    }
    let host_level = level.checked_sub(base)?;
    let depth = if three_d { (u32::from(d.DepthOrArraySize) >> host_level).max(1) } else { slices };
    Some(Plan {
        parts,
        total,
        rows,
        row_bytes: u32::try_from(row_bytes).ok()?,
        width: u32::try_from((d.Width >> host_level).max(1)).ok()?,
        height: (d.Height >> host_level).max(1),
        depth,
    })
}

/// Substitute the detiler's offsets and pitches without changing slice order.
fn upload_footprints(
    parts: &mut [(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    copies: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
) -> Result<(), u32> {
    for (sub, footprint) in parts {
        *footprint = copies.iter().find(|c| c.0 == *sub).ok_or(*sub)?.1;
    }
    Ok(())
}

/// Packs unsent rows directly from the write-combined upload mapping.
///
/// # Safety
/// `base` holds every footprint in `parts`, the rows are immutable for the
/// duration of the read, and the upload producer's writes are ordered before
/// this call.
unsafe fn tight_upload(
    base: *const u8,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    rows: u32,
    row_bytes: u32,
) -> Vec<u8> {
    #[cfg(target_arch = "x86_64")]
    if row_bytes >= 32
        && std::arch::is_x86_feature_detected!("avx2")
        && parts.iter().all(|(_, f)| {
            base.wrapping_add(f.Offset as usize).addr().is_multiple_of(32)
                && f.Footprint.RowPitch.is_multiple_of(32)
        })
    {
        // SAFETY: AVX2 is available and every row starts on a 32-byte boundary.
        return unsafe { tight_upload_avx2(base, parts, rows, row_bytes) };
    }
    // SAFETY: SSE2 is baseline on x86-64. The MIPS mutex hand-off flushes
    // the producer's WC buffers across threads. MFENCE adds local WC
    // ordering on the scalar fallback path.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        std::arch::x86_64::_mm_mfence();
    }
    // SAFETY: the caller keeps every footprint mapped and immutable.
    unsafe { tight(base, parts, rows, row_bytes) }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn tight_upload_avx2(
    base: *const u8,
    parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)],
    rows: u32,
    row_bytes: u32,
) -> Vec<u8> {
    use std::arch::x86_64::{_mm_mfence, _mm256_storeu_si256, _mm256_stream_load_si256};

    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let capacity = parts
        .iter()
        .map(|(_, f)| f.Footprint.Depth as usize * rows * row_bytes)
        .sum();
    let mut out = Vec::with_capacity(capacity);

    // SAFETY: the MIPS mutex hand-off flushes the producer's WC buffers
    // across threads. The reader pairs MFENCE with MOVNTDQA as Intel
    // recommends for local WC ordering.
    // Each aligned vector stays within its row; the scalar tail completes it.
    unsafe {
        _mm_mfence();
        for (_, f) in parts {
            let pitch = f.Footprint.RowPitch as usize;
            for row in 0..f.Footprint.Depth as usize * rows {
                let src = base.add(f.Offset as usize + row * pitch);
                let end = row_bytes - row_bytes % 32;
                let dst = out.spare_capacity_mut().as_mut_ptr().cast::<u8>();
                for at in (0..end).step_by(32) {
                    _mm256_storeu_si256(
                        dst.add(at).cast(),
                        _mm256_stream_load_si256(src.add(at).cast()),
                    );
                }
                std::ptr::copy_nonoverlapping(src.add(end), dst.add(end), row_bytes - end);
                out.set_len(out.len() + row_bytes);
            }
        }
        _mm_mfence();
    }
    out
}

/// The pieces `parts` (footprints from `base`) as one plain image: per
/// piece, per depth slice, `rows` rows of `row_bytes`.
///
/// # Safety
/// `base` holds every footprint.
unsafe fn tight(base: *const u8, parts: &[(u32, D3D12_PLACED_SUBRESOURCE_FOOTPRINT)], rows: u32, row_bytes: u32) -> Vec<u8> {
    let (rows, row_bytes) = (rows as usize, row_bytes as usize);
    let mut out = Vec::with_capacity(parts.iter().map(|(_, f)| f.Footprint.Depth as usize * rows * row_bytes).sum());
    for (_, f) in parts {
        let pitch = f.Footprint.RowPitch as usize;
        let count = f.Footprint.Depth as usize * rows;
        let (count, bytes) = if pitch == row_bytes && count != 0 { (1, count * row_bytes) } else { (count, row_bytes) };
        for row in 0..count {
            // SAFETY: the caller holds the footprint. With no row padding its rows are contiguous.
            let from = unsafe { std::slice::from_raw_parts(base.add(f.Offset as usize + row * pitch), bytes) };
            out.extend_from_slice(from);
        }
    }
    out
}

#[cfg(test)]
mod upload_row_tests {
    use super::*;

    #[test]
    fn upload_rows_keep_slice_order_and_exclude_padding() {
        #[repr(align(32))]
        struct Mapped([u8; 512]);
        let mapped = Mapped(std::array::from_fn(|i| (i ^ (i >> 4)) as u8));
        for (offset, pitch) in [(32, 96), (33, 96), (32, 97)] {
            let footprint = |at| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: at as u64,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    RowPitch: pitch as u32,
                    Depth: 2,
                    ..Default::default()
                },
                ..Default::default()
            };
            let parts = [(5, footprint(256 + offset)), (1, footprint(offset))];
            for width in [31, 32, 49, 64, 81] {
                // SAFETY: both footprints hold two rows wholly inside the mapping.
                let got = unsafe { tight_upload(mapped.0.as_ptr(), &parts, 1, width) };
                let expected: Vec<_> = [
                    256 + offset,
                    256 + offset + pitch,
                    offset,
                    offset + pitch,
                ]
                .into_iter()
                .flat_map(|at| {
                    let at = at as usize;
                    mapped.0[at..at + width as usize].iter().copied()
                })
                .collect();
                assert_eq!(
                    got,
                    expected,
                    "offset={offset}, pitch={pitch}, width={width}"
                );

                #[cfg(target_arch = "x86_64")]
                if offset == 32
                    && pitch == 96
                    && width == 81
                    && std::arch::is_x86_feature_detected!("avx2")
                {
                    // SAFETY: the CPU supports AVX2 and the mapped rows are 32-byte aligned.
                    let avx2 = unsafe { tight_upload_avx2(mapped.0.as_ptr(), &parts, 1, width) };
                    assert_eq!(avx2, expected);
                }
            }
        }
    }
}

#[cfg(test)]
mod upload_image_tests {
    /// Run with `cargo test -p larp-gpu --lib detile_output_vector_growth_benchmark -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual allocation microbenchmark"]
    fn detile_output_vector_growth_benchmark() {
        fn growth<T>(v: &mut Vec<T>, n: usize, mut item: impl FnMut(usize) -> T) -> usize {
            let mut count = 0;
            let mut cap = v.capacity();
            for i in 0..n {
                v.push(item(i));
                if v.capacity() != cap {
                    count += 1;
                    cap = v.capacity();
                }
            }
            count
        }

        fn part(i: usize) -> super::DetilePart {
            (
                if i < 3 { 0 } else { 1 },
                i as u32,
                0,
                super::D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(),
                1,
                0,
            )
        }

        let mut baseline = [0usize; 4];
        let mut reserved_initial = [0usize; 4];
        let mut reserved_followup = [0usize; 4];
        for _ in 0..10_000 {
            let mut parts = Vec::new();
            baseline[0] += growth(&mut parts, 36, part);
            let mut d = super::Detiled {
                upload: None,
                base: std::ptr::null(),
                done: Vec::new(),
                misplaced: false,
                cpu: Vec::new(),
                hashes: Vec::new(),
            };
            baseline[1] += growth(&mut d.done, 36, |i| (i as u32, 0));
            baseline[2] += growth(&mut d.hashes, 36, |i| ((i as u32, 0), 0));
            baseline[3] += growth(&mut d.cpu, 3, |i| (i as u32, Vec::new()));
            std::hint::black_box((parts, d));

            let mut parts = Vec::new();
            let before = parts.capacity();
            parts.reserve(36);
            reserved_initial[0] += usize::from(parts.capacity() != before);
            reserved_followup[0] += growth(&mut parts, 36, part);

            let mut d = super::Detiled {
                upload: None,
                base: std::ptr::null(),
                done: Vec::new(),
                misplaced: false,
                cpu: Vec::new(),
                hashes: Vec::new(),
            };
            let before_done = d.done.capacity();
            let before_hashes = d.hashes.capacity();
            let before_cpu = d.cpu.capacity();
            super::reserve_detile_outputs(&mut d, &parts, true, true);
            reserved_initial[1] += usize::from(d.done.capacity() != before_done);
            reserved_initial[2] += usize::from(d.hashes.capacity() != before_hashes);
            reserved_initial[3] += usize::from(d.cpu.capacity() != before_cpu);

            reserved_followup[1] += growth(&mut d.done, 36, |i| (i as u32, 0));
            reserved_followup[2] += growth(&mut d.hashes, 36, |i| ((i as u32, 0), 0));
            reserved_followup[3] += growth(&mut d.cpu, 3, |i| (i as u32, Vec::new()));
            std::hint::black_box((parts, d));
        }

        assert!(
            baseline
                .iter()
                .zip(reserved_initial)
                .all(|(before, initial)| *before >= initial),
            "initial reservations must not create more capacity changes than incremental growth"
        );
        assert_eq!(
            reserved_followup, [0; 4],
            "no populated vector may grow after reservation"
        );
        eprintln!(
            "36-part whole read, 10,000 iterations: baseline growths {baseline:?}; \
             observed initial capacity changes {reserved_initial:?}; \
             post-reservation growths {reserved_followup:?}"
        );
    }
    use super::*;

    #[test]
    fn incomplete_upgrade_preserves_the_store_hold_and_defers_the_unused_texture() {
        let key = [3, 0, 0, 0, 256, 0, 256, 0x2_0001, 28, 1, 0, 0, 0, 0];
        let old = Hosted::with_drop_probe(|| {});
        let old_shape = crate::texevents::handle_shape(&key, 1).expect("coarse chain");
        let name = Name { path: 1, index: 3, first: 1 };
        let mut store = Store::default();
        assert!(store.enter(name, key, &old, None));
        let mut r = Record {
            range: Range {
                kind: Kind::Whole, texinfo: 0, class: 0, desc: key, first: 1, size: 0,
                cpu_read: false, shifted: false, content: None,
            },
            key,
            shown: Some((1, old_shape, old.clone())),
            shown_name: Some(name),
            shown_whole: true,
            shown_hashes: None,
            target: 0,
            changes: VecDeque::new(),
            next_change: 2,
            short: false,
            again_failed: 0,
            cpu_slices: BTreeMap::new(),
            cpu_image: None,
            loaded: None,
        };
        let candidate = Hosted::with_drop_probe(|| {});
        let weak = Arc::downgrade(&candidate);
        r.changes.push_back(Change {
            id: 1, first: 0, new: (0, 1),
            shape: Some(crate::texevents::handle_shape(&key, 0).expect("full layout")),
            hosted: Some(candidate), open: 0, issued: true, done: DonePieces::new(0..1, 1),
            name: None, found: false, found_hashes: None, hashes: Hashes::new(),
            lost: false, again: false, base_refused: false,
        });
        advance(&mut store, HANDLE | 0xffe9 << 24 | 1, &mut r);
        assert!(r.changes.is_empty());
        assert_eq!(r.target, 0);
        assert!(r.shown_whole);
        assert_eq!(r.shown_name, Some(name));
        assert!(Arc::ptr_eq(&r.shown.as_ref().expect("still shown").2, &old));
        assert_eq!(store.by_name[&name].users, 1);
        assert!(weak.upgrade().is_some());
        store.deferred.clear();
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn an_incomplete_upgrade_keeps_a_complete_mip_chain() {
        for slices in [2, 40] {
            let mut done = DonePieces::new(0..2, slices);
            done.extend((0..2).flat_map(|l| (0..slices).map(move |s| (l, s))).skip(1).collect());
            let complete = done.missing(0..2, slices) == 0;
            assert!(keep_previous_chain(Some(2), 0, complete));
            assert!(!keep_previous_chain(None, 0, complete));
            assert!(!keep_previous_chain(Some(2), 3, complete));
            assert!(!keep_previous_chain(Some(2), 2, complete));
            done.extend(vec![(0, 0)]);
            assert!(!keep_previous_chain(Some(2), 0, done.missing(0..2, slices) == 0));
        }
        // A missing intermediate level can also invalidate a later upgrade
        // even if all of that later change's incoming pieces landed.
        assert!(keep_previous_chain(Some(3), 1, false));
    }

    #[test]
    fn piece_coverage_matches_the_level_slice_grid_across_reads() {
        for (start, end, slices) in [
            (7, 3, 5), (1, 2, 0), (3, 4, 1), (2, 8, 6), (4, 12, 8),
            (2, 7, 13), (2, 16, 2048), (15, 16, 2048), (16, 18, 40),
        ] {
            let levels = start..end;
            let mut pieces = DonePieces::new(levels.clone(), slices);
            let mut seen = BTreeSet::new();
            let mut check = |batch: Vec<(u32, u32)>| {
                seen.extend(batch.iter().copied());
                pieces.extend(batch);
                let expected = levels.clone()
                    .flat_map(|level| (0..slices).map(move |slice| (level, slice)))
                    .filter(|pair| !seen.contains(pair))
                    .count();
                assert_eq!(pieces.missing(levels.clone(), slices), expected);
            };
            check(vec![(0, 0), (start, slices), (end, 0), (u32::MAX, 0), (start, u32::MAX)]);
            for level in levels.clone().rev() {
                check((0..slices).rev().map(|slice| (level, slice)).collect());
                check(vec![(level, 0), (level, 0)]);
            }
        }
    }

    #[test]
    fn large_piece_coverage_stores_one_mask_per_present_slice() {
        let mut pieces = DonePieces::new(0..16, 2048);
        let DonePieces::SliceMasks(empty) = &pieces else { panic!("large array uses sparse masks") };
        assert!(empty.is_empty());
        pieces.extend(vec![(0, 2047), (15, 2047), (15, 2047), (16, 2047), (0, u32::MAX)]);
        assert_eq!(pieces.missing(0..16, 2048), 2048 * 16 - 2);
        let DonePieces::SliceMasks(masks) = &pieces else { panic!("mask variant is retained") };
        assert_eq!(masks.len(), 2);
        assert_eq!(masks[&2047], 0x8001);
        assert_eq!(masks[&u32::MAX], 1);
        assert!(matches!(DonePieces::new(16..18, 40), DonePieces::Many(_)));
        assert!(matches!(DonePieces::new(0..8, 8), DonePieces::Inline { .. }));
    }

    /// cargo test -p larp-gpu --lib mip_piece_cost -- --ignored --nocapture
    #[test]
    #[ignore = "CPU microbenchmark"]
    fn mip_piece_cost() {
        for (n, slices) in [(12, 1), (6, 6), (8, 8), (12, 64)] {
            let input: Vec<_> = (0..slices).flat_map(|s| (0..n).map(move |l| (l, s))).collect();
            let cases = vec![input; 512];
            let start = std::time::Instant::now();
            for batch in cases {
                let mut pieces = DonePieces::new(0..n, slices);
                pieces.extend(batch);
                assert_eq!(std::hint::black_box(pieces.missing(0..n, slices)), 0);
            }
            eprintln!("{n} levels, {slices} slices, 512 changes {:?}", start.elapsed());
        }
    }

    #[test]
    fn copy_subresource_capacity_reserves_only_complete_mip_grids() {
        assert_eq!(super::copy_subresource_capacity(true, 6, 6), 36);
        assert_eq!(super::copy_subresource_capacity(false, 6, 6), 0);
        assert_eq!(super::copy_subresource_capacity(true, 0, 6), 0);
        assert_eq!(super::copy_subresource_capacity(true, usize::MAX, 2), 0);
    }

    #[test]
    fn copy_subresource_pool_reuses_and_clears_buffers() {
        let pool = super::CopyPool::default();
        let mut first = pool.take(36);
        first.extend((0..36).map(|i| (i, i)));
        let pointer = first.as_ptr();
        pool.recycle(first, crate::commit_pressure::CommitPressure::Normal);

        let second = pool.take(36);
        assert_eq!(second.as_ptr(), pointer);
        assert!(second.is_empty());
    }

    #[test]
    fn copy_subresource_pool_prefers_smallest_fit() {
        let pool = super::CopyPool::default();
        let small = Vec::with_capacity(36);
        let small_pointer = small.as_ptr();
        pool.recycle(small, crate::commit_pressure::CommitPressure::Normal);

        let large = Vec::with_capacity(72);
        let large_pointer = large.as_ptr();
        pool.recycle(large, crate::commit_pressure::CommitPressure::Normal);

        let reused = pool.take(36);
        assert_eq!(reused.as_ptr(), small_pointer);
        assert_ne!(reused.as_ptr(), large_pointer);
    }

    #[test]
    fn copy_subresource_pool_is_nonblocking_bounded_and_pressure_aware() {
        let pool = super::CopyPool::default();
        let guard = pool.0.lock().unwrap();
        let values = pool.take(36);
        assert!(values.capacity() >= 36);
        pool.recycle(values, crate::commit_pressure::CommitPressure::Normal);
        drop(guard);
        assert!(pool.0.lock().unwrap().is_empty());

        pool.recycle(Vec::new(), crate::commit_pressure::CommitPressure::Normal);
        assert!(pool.0.lock().unwrap().is_empty());

        let oversized = Vec::with_capacity(super::CopyPool::MAX_CAPACITY + 1);
        pool.recycle(oversized, crate::commit_pressure::CommitPressure::Normal);
        assert!(pool.0.lock().unwrap().is_empty());

        let values = pool.take(36);
        pool.recycle(values, crate::commit_pressure::CommitPressure::Normal);
        assert_eq!(pool.0.lock().unwrap().len(), 1);
        let values = Vec::with_capacity(36);
        pool.recycle(values, crate::commit_pressure::CommitPressure::Critical);
        assert!(pool.0.lock().unwrap().is_empty());
    }

    /// cargo test -p larp-gpu --lib mip_copy_subresource_pool_benchmark -- --ignored --nocapture
    #[test]
    #[ignore = "CPU allocation microbenchmark"]
    fn mip_copy_subresource_pool_benchmark() {
        const ITERATIONS: usize = 10_000;
        const LEVELS: usize = 6;
        const SLICES: u32 = 6;
        let count = super::copy_subresource_capacity(true, LEVELS, SLICES);
        let pool = super::CopyPool::default();
        let mut baseline_growths = 0;
        let mut pooled_growths = 0;
        let mut pooled_reuses = 0;
        let mut previous_pointer = None;

        for _ in 0..ITERATIONS {
            let mut baseline = Vec::<(u32, u32)>::new();
            for i in 0..count {
                let before = baseline.capacity();
                baseline.push((i as u32, i as u32));
                baseline_growths += usize::from(baseline.capacity() != before);
            }

            let mut pooled = pool.take(count);
            let pointer = pooled.as_ptr();
            if previous_pointer == Some(pointer) {
                pooled_reuses += 1;
            } else {
                previous_pointer = Some(pointer);
            }
            for i in 0..count {
                let before = pooled.capacity();
                pooled.push((i as u32, i as u32));
                pooled_growths += usize::from(pooled.capacity() != before);
            }
            pool.recycle(pooled, crate::commit_pressure::CommitPressure::Normal);
            std::hint::black_box(baseline);
        }

        let pooled_allocations = ITERATIONS - pooled_reuses;
        assert!(baseline_growths > pooled_allocations);
        assert_eq!(pooled_growths, 0);
        assert_eq!(pooled_reuses, ITERATIONS - 1);
        eprintln!(
            "{count}-subresource copy, {ITERATIONS} iterations: baseline growth allocations \
             {baseline_growths}; pooled buffer allocations {pooled_allocations}; reuses \
             {pooled_reuses}; pooled push growths {pooled_growths}"
        );
    }

    #[test]
    fn detile_output_reservation_skips_disabled_and_absent_outputs() {
        fn part(i: usize) -> super::DetilePart {
            (
                if i < 3 { 0 } else { 1 },
                i as u32,
                0,
                super::D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(),
                1,
                0,
            )
        }

        let parts: Vec<_> = (0..36).map(part).collect();
        let mut disabled = super::Detiled {
            upload: None,
            base: std::ptr::null(),
            done: Vec::new(),
            misplaced: false,
            cpu: Vec::new(),
            hashes: Vec::new(),
        };
        super::reserve_detile_outputs(&mut disabled, &parts, false, false);
        assert!(disabled.done.capacity() >= parts.len());
        assert_eq!(disabled.hashes.capacity(), 0);
        assert_eq!(disabled.cpu.capacity(), 0);

        let shifted: Vec<_> = (0..36)
            .map(|i| {
                let mut part = part(i);
                part.0 += 1;
                part
            })
            .collect();
        let mut no_level_zero = super::Detiled {
            upload: None,
            base: std::ptr::null(),
            done: Vec::new(),
            misplaced: false,
            cpu: Vec::new(),
            hashes: Vec::new(),
        };
        super::reserve_detile_outputs(&mut no_level_zero, &shifted, true, true);
        assert!(no_level_zero.done.capacity() >= shifted.len());
        assert!(no_level_zero.hashes.capacity() >= shifted.len());
        assert_eq!(no_level_zero.cpu.capacity(), 0);
    }


    #[test]
    #[ignore = "requires a D3D12 host"]
    fn detile_keeps_tight_cpu_rows_for_whole_and_partial_arrays() {
        assert!(crate::host::host().is_some());
        let desc = [3, 0, 0, 0, 53, 0, 32, 3 | (2 << 16), 28, 1, 0, 0, 0, 0];
        let shape = crate::texevents::handle_shape(&desc, 0).unwrap();
        let hosted = Hosted::for_handle(&shape).unwrap();
        let layout = shape.layout();
        let mut tiled = vec![0; layout.size as usize];
        let mut expected = Vec::new();
        for slice in 0..3 {
            let pixels: Vec<_> = (0..53 * 32 * 4).map(|i| (i / 53 + slice * 37) as u8).collect();
            layout.tile(&mut tiled, 0, slice, &pixels, 53 * 4, pixels.len()).unwrap();
            expected.push((slice, pixels));
        }
        let full = detile(&shape, &hosted, (0, 2), 0, &tiled, true, None, DETILED_BYTES, true);
        assert!(!full.misplaced);
        assert_eq!(full.done, [(0, 0), (1, 0), (0, 1), (1, 1), (0, 2), (1, 2)]);
        assert!(full.cpu == expected);
        let stride = layout.slice_size as usize;
        let part = detile(&shape, &hosted, (0, 2), layout.slice_size, &tiled[stride..2 * stride],
            true, None, DETILED_BYTES, true);
        assert!(!part.misplaced);
        assert_eq!(part.done, [(0, 1), (1, 1)]);
        assert_eq!(part.hashes, full.hashes[2..4]);
        assert!(part.cpu == expected[1..2]);
    }

    /// Exercise the actual detile/upload planning path, not just
    /// GetCopyableFootprints metadata. The baseline uses the same full
    /// layout and zero shift as an explicit image: this disables reuse
    /// without changing the layout, selected levels or tiling.
    #[cfg(all(windows, feature = "diagnostics"))]
    #[test]
    #[ignore = "requires native Windows D3D12 host and a fresh process"]
    fn reused_mip_footprints_preserve_detiled_bytes_hashes_and_upload_order() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "reused_mip_footprints_preserve_detiled_bytes_hashes_and_upload_order",
            &[("LARP_MIP_REUSE_FOOTPRINTS", "1")],
            reused_mip_footprints_parity_body,
        );
    }

    #[cfg(all(windows, feature = "diagnostics"))]
    fn reused_mip_footprints_parity_body() {
        assert!(crate::host::host().is_some(), "native D3D12 host required");
        assert!(crate::texevents::reuse_mip_footprints(), "native Windows reuse path required");
        let counters = || super::FOOTPRINT_REUSE.each_ref().map(|n| n.swap(0, std::sync::atomic::Ordering::Relaxed));
        let _ = counters();
        // One array of each allowlisted GPU format. BC top dimensions are
        // multiples of four, with edge blocks in the smaller mip; RGBA has
        // an odd width. All shapes fit the cap and are cold in this child.
        for (format, width, height) in [(28, 53, 32), (71, 52, 36), (98, 52, 36)] {
            let desc = [3,0,0,0,width,0,height,3 | (2 << 16),format,1,0,0,0,0];
            let shape = crate::texevents::handle_shape(&desc, 0).expect("synthetic shape");
            let hosted = Hosted::for_handle(&shape).expect("host texture for synthetic shape");
            let layout = shape.layout();
            assert!(!layout.thick);
            assert_eq!(layout.slices, 3);
            assert_eq!(layout.desc.mips, 2);
            assert_eq!(layout.desc.samples, 1);
            assert!(shape.cached_mip_footprint_rows(hosted.desc()).is_none(), "test shape must start cold");
            let mut tiled = vec![0u8; usize::try_from(layout.size).unwrap()];
            let mut expected = Vec::new();
            for slice in 0..layout.slices {
                for level in 0..layout.desc.mips {
                    let mip = &layout.mips[level as usize];
                    let row = mip.width.checked_mul(layout.desc.element_bytes).unwrap();
                    let len = row.checked_mul(mip.height).unwrap();
                    let pixels: Vec<_> = (0..len).map(|i| {
                        (i.wrapping_mul(17).wrapping_add(i / 11)
                           .wrapping_add(slice * 53 + level * 29 + format)) as u8
                    }).collect();
                    layout.tile(&mut tiled, level, slice, &pixels, usize::try_from(row).unwrap(), pixels.len())
                        .expect("synthetic tile");
                    expected.push(((level, slice), pixels));
                }
            }

            // A whole image with the same layout/zero shift yields the old
            // individual-query path, including every production placement,
            // upload and piece-hash calculation.
            let baseline_image = (layout.clone(), 0);
            let inspect = |out: &super::Detiled, levels: (u32,u32)| {
                assert!(!out.misplaced);
                let wanted: Vec<_> = expected.iter()
                    .filter(|((level, _), _)| *level >= levels.0 && *level < levels.1).collect();
                assert_eq!(out.done, wanted.iter().copied().map(|(pos, _)| *pos).collect::<Vec<_>>());
                let Some(super::Op::Upload { copies, .. }) = &out.upload else { panic!("no upload for valid synthetic image"); };
                assert_eq!(copies.len(), wanted.len());
                assert_eq!(out.hashes.len(), wanted.len());
                let base_offset = copies.first().unwrap().1.Offset;
                let mut recipe = Vec::new();
                for (i, ((sub, f), ((level, slice), pixels))) in copies.iter().zip(wanted.iter().copied()).enumerate() {
                    let expected_sub = *slice * layout.desc.mips + *level;
                    assert_eq!(*sub, expected_sub, "subresource order");
                    let (_, rows, row_bytes, _) = super::footprint(hosted.desc(), *sub).expect("driver reference footprint");
                    let row_bytes = u32::try_from(row_bytes).unwrap();
                    // SAFETY: Detiled's live Upload owns the mapping and
                    // arena pin, copies are the just-written footprints,
                    // and no GPU submission or other writer uses this cut.
                    let tight = unsafe { super::tight_upload(out.base, &[(*sub,*f)], rows, row_bytes) };
                    assert_eq!(&tight, pixels, "format {format}, level {level}, slice {slice}");
                    let hash = u64::from_le_bytes(blake3::hash(pixels).as_bytes()[..8].try_into().unwrap());
                    assert_eq!(out.hashes[i], ((*level,*slice), hash));
                    recipe.push((*sub,f.Offset.checked_sub(base_offset).unwrap(), f.Footprint.Format.0,
                        f.Footprint.Width,f.Footprint.Height,f.Footprint.Depth,f.Footprint.RowPitch,rows,row_bytes));
                }
                let cpu: Vec<_> = wanted.iter().copied().filter(|((level,_),_)| *level == 0)
                    .map(|((_,slice), pixels)| (*slice, pixels.clone())).collect();
                assert_eq!(out.cpu, cpu);
                recipe
            };

            let baseline = detile(&shape,&hosted,(0,2),0,&tiled,true,Some(&baseline_image),DETILED_BYTES,true);
            let old_recipe = inspect(&baseline,(0,2));
            assert_eq!(counters(), [0,0,0], "explicit image is never reused");
            assert!(shape.cached_mip_footprint_rows(hosted.desc()).is_none());
            drop(baseline);

            let cold = detile(&shape,&hosted,(0,2),0,&tiled,true,None,DETILED_BYTES,true);
            assert_eq!(inspect(&cold,(0,2)), old_recipe);
            assert_eq!(counters(), [1,6,0], "actual cold batch and cached part path");
            assert!(shape.cached_mip_footprint_rows(hosted.desc()).is_some());
            drop(cold);

            let warm = detile(&shape,&hosted,(0,2),0,&tiled,true,None,DETILED_BYTES,true);
            assert_eq!(inspect(&warm,(0,2)), old_recipe);
            assert_eq!(counters(), [0,6,0], "warm path reused every part");
            drop(warm);

            // Nonzero first mip must re-place the subset relative to its
            // first copy, not replay shape-wide offsets.
            let baseline = detile(&shape,&hosted,(1,2),0,&tiled,true,Some(&baseline_image),DETILED_BYTES,true);
            let subset_recipe = inspect(&baseline,(1,2));
            drop(baseline);
            assert_eq!(counters(), [0,0,0]);
            let subset = detile(&shape,&hosted,(1,2),0,&tiled,true,None,DETILED_BYTES,true);
            assert_eq!(inspect(&subset,(1,2)), subset_recipe);
            assert_eq!(counters(), [0,3,0], "warm subset reuses exactly the selected parts");
            drop(subset);
        }
    }

    #[test]
    fn late_storage_enqueue_still_pins_the_buffer_after_issue_and_release() {
        let handle = hand_out(&Range {
            kind: Kind::Whole, texinfo: 0, class: 0, desc: [0; 14], first: 0,
            size: 64, cpu_read: true, shifted: false, content: None,
        });
        let at = read_into(handle, 0, 64) as usize;
        issued(handle);
        assert!(reads_pending(handle));
        let first = destination(at, 32);
        let Destination::Buffer(hold) = &first else { panic!("missing first storage hold") };
        let memory = Arc::downgrade(&hold.memory);
        release(handle);
        landed(first, true);
        // A subsequent enqueue is the first point at which the storage
        // queue acquires a reference to the second half.
        let last = destination(at + 32, 32);
        let Destination::Buffer(hold) = &last else { panic!("late enqueue lost the registration") };
        assert!(Arc::ptr_eq(&memory.upgrade().unwrap(), &hold.memory));
        landed(last, false);
        assert!(memory.upgrade().is_none());
    }

    #[test]
    fn overlapping_storage_requests_keep_the_buffer_until_the_gap_lands() {
        let handle = hand_out(&Range {
            kind: Kind::Whole, texinfo: 0, class: 0, desc: [0; 14], first: 0,
            size: 64, cpu_read: true, shifted: false, content: None,
        });
        let at = read_into(handle, 0, 64) as usize;
        issued(handle);
        let tail = destination(at + 32, 32);
        let Destination::Buffer(hold) = &tail else { panic!("missing tail hold") };
        let memory = Arc::downgrade(&hold.memory);
        let overlap = destination(at + 16, 32);
        release(handle);
        landed(tail, true);
        landed(overlap, true);
        // Two 32-byte requests have ended, but their overlap means the
        // first 16 bytes are still missing. A gap must not retire the buffer.
        let head = destination(at, 8);
        let Destination::Buffer(hold) = &head else { panic!("overlap caused premature retirement") };
        assert!(Arc::ptr_eq(&memory.upgrade().unwrap(), &hold.memory));
        landed(head, true);
        let bridge = destination(at + 8, 8);
        let Destination::Buffer(hold) = &bridge else { panic!("gap caused premature retirement") };
        assert!(Arc::ptr_eq(&memory.upgrade().unwrap(), &hold.memory));
        landed(bridge, false);
        assert!(memory.upgrade().is_none());
    }

    #[test]
    fn read_pool_reuses_exact_sizes_clears_short_write_gaps_and_yields_to_pressure() {
        use crate::commit_pressure::CommitPressure::{Normal, Tight};
        let pool = ReadPool::default();
        let dirty = vec![0xBC; 64].into_boxed_slice();
        let address = dirty.as_ptr();
        pool.recycle(dirty, Normal);
        let other = pool.zeroed(63);
        assert_ne!(other.as_ptr(), address);
        let clean = pool.zeroed(64);
        assert_eq!(clean.as_ptr(), address);
        assert_eq!(&*clean, &[0; 64]);
        for _ in 0..=ReadPool::SLOTS {
            pool.recycle(vec![1; 16].into_boxed_slice(), Normal);
        }
        assert_eq!(pool.0.lock().unwrap().len(), ReadPool::SLOTS);
        pool.recycle(clean, Tight);
        assert!(pool.0.lock().unwrap().is_empty());
        pool.recycle(vec![0; ReadPool::LIMIT].into_boxed_slice(), Normal);
        pool.recycle(other, Normal);
        assert_eq!(pool.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn partial_array_reads_select_only_intersecting_slices_and_rebase_levels() {
        use larp_formats::texture::{Desc, Dimension, Layout, Swizzle};
        let layout = Layout::new(&Desc {
            dimension: Dimension::Tex2d, width: 256, height: 128, depth: 6, mips: 3,
            element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::SW_4KB_S,
        }).unwrap();
        let stride = layout.slice_size;
        assert_eq!(read_slices(&layout, stride, 2 * stride), 1..2);
        assert_eq!(read_slices(&layout, stride - 1, 2 * stride + 1), 0..3);
        assert_eq!(read_slices(&layout, layout.size, u64::MAX), 6..6);
        let mut tiled = vec![0; layout.size as usize];
        let rows: Vec<_> = (0..256 * 128 * 4).map(|i| (i ^ (i >> 10)) as u8).collect();
        layout.tile(&mut tiled, 0, 3, &rows, 1024, rows.len()).unwrap();
        let start = 3 * stride + layout.mips[0].offset;
        let bytes = &tiled[start as usize..(4 * stride) as usize];
        let part = relocated(&layout, 3, start, bytes.len() as u64);
        let mut got = vec![0; rows.len()];
        part.detile(bytes, 0, 0, &mut got, 1024, rows.len()).unwrap();
        assert!(got == rows);
    }

    #[test]
    fn prefix_rebuild_holds_the_tail_and_stops_before_larger_levels() {
        use larp_formats::texture::{Desc, Dimension, Layout, Swizzle};
        let desc = Desc {
            dimension: Dimension::Tex2d, width: 1024, height: 1024, depth: 1, mips: 11,
            element_bytes: 4, block: 1, samples: 1, swizzle: Swizzle::SW_64KB_S,
        };
        let layout = Layout::new(&desc).unwrap();
        assert!(prefix_storage(&layout, 0).is_empty());
        let mut full = vec![0; layout.size as usize];
        for len in [32, 65536, 65537, layout.size as usize] {
            let mut prefix = prefix_storage(&layout, len);
            if len <= 65536 {
                assert_eq!(prefix.len(), 65536);
                assert!(prefix.len() < full.len());
            }
            for (level, m) in layout.mips.iter().enumerate() {
                let pitch = m.width as usize * 4;
                let rows = vec![level as u8 + 1; pitch * m.height as usize];
                layout.tile(&mut full, level as u32, 0, &rows, pitch, rows.len()).unwrap();
                if m.offset < len as u64 {
                    layout.tile(&mut prefix, level as u32, 0, &rows, pitch, rows.len()).unwrap();
                }
            }
            assert!(prefix[..len] == full[..len]);
        }
    }

    #[test]
    fn packed_rows_keep_depth_planes_and_skip_padding_between_rows() {
        let footprint = |offset, pitch, depth| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: offset,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: pitch, Depth: depth, ..Default::default() },
        };
        let parts = [(2, footprint(1, 2, 2)), (6, footprint(10, 3, 1))];
        let mapped = [0, 1, 2, 3, 4, 5, 6, 7, 8, 0, 9, 10, 0, 11, 12];
        // SAFETY: the two footprints occupy bytes 1..9 and 10..15 in mapped.
        let image = unsafe { tight(mapped.as_ptr(), &parts, 2, 2) };
        assert_eq!(image, [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]);
    }

    /// `cargo test --release -p larp-gpu --lib bench_level_readback -- --ignored --nocapture --test-threads=1`
    #[test]
    #[ignore = "D3D12 readback benchmark"]
    fn bench_level_readback() {
        let Some(host) = crate::host::host() else {
            eprintln!("skipping level readback without a supported D3D12 device");
            return;
        };
        // RGBA8, one level. The first width needs padding in the readback buffer.
        for (w, h) in [(253, 256), (1024, 1024), (1920, 1080)] {
            let desc = [3, 0, 0, 0, w, 0, h, 1 | (1 << 16), 28, 1, 0, 0, 0, 0];
            let shape = crate::texevents::handle_shape(&desc, 0).unwrap();
            let layout = shape.layout();
            let pixels: Vec<_> = (0..w * h * 4).map(|i| (i * 7 + i / 61) as u8).collect();
            let mut tiled = vec![0; layout.size as usize];
            layout.tile(&mut tiled, 0, 0, &pixels, w as usize * 4, pixels.len()).unwrap();
            let handle = hand_out_loaded(&Loaded {
                texture: 1,
                desc,
                memory: tiled.as_ptr() as usize,
                size: layout.size,
                row_prefix_len: 0,
            });
            field_names(handle, true);
            let list = host.new_list().unwrap();
            list.close();
            host.execute(&[&list]);
            assert!(with_mips(|m| record(m, handle).unwrap().loaded.as_ref().unwrap().sent));
            assert!(level_image(handle, 0).unwrap().bytes.as_ref() == pixels);
            let start = std::time::Instant::now();
            for _ in 0..16 {
                std::hint::black_box(level_image(handle, 0).unwrap());
            }
            println!("{w} x {h} RGBA8 readback in {:?} per image", start.elapsed() / 16);
            field_names(handle, false);
        }
    }

    #[test]
    fn unsent_image_uses_upload_footprints_in_level_order() {
        let footprint = |offset, pitch| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: offset,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { RowPitch: pitch, Depth: 1, ..Default::default() },
        };
        let mut level = [(2, footprint(0, 2)), (6, footprint(4, 2))];
        let copies = [(6, footprint(0, 3)), (2, footprint(8, 4))];
        upload_footprints(&mut level, &copies).unwrap();

        let mapped = [21, 22, 0, 23, 24, 0, 0, 0, 11, 12, 0, 0, 13, 14];
        // SAFETY: both remapped footprints are within `mapped`.
        let image = unsafe { tight(mapped.as_ptr(), &level, 2, 2) };
        assert_eq!(image, [11, 12, 13, 14, 21, 22, 23, 24]);
        assert_eq!(upload_footprints(&mut level, &copies[..1]), Err(2));
    }

    #[test]
    fn detile_part_placement_covers_padded_last_row_and_rejects_overflow() {
        let footprint = |offset, pitch, depth| D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: offset,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                RowPitch: pitch,
                Depth: depth,
                ..Default::default()
            },
        };
        let mut one_by_one = footprint(99, 256, 1);
        assert_eq!(place_detile_part(0, &mut one_by_one, 1, 4), Some(256));
        assert_eq!(one_by_one.Offset, 0);

        let mut tex_32 = footprint(0, 256, 1);
        assert_eq!(place_detile_part(256, &mut tex_32, 32, 8_064), Some(512 + 8_192));
        assert_eq!(tex_32.Offset, 512);

        let mut overflow = footprint(7, u32::MAX, 2);
        assert_eq!(place_detile_part(0, &mut overflow, u32::MAX, 4), None);
        assert_eq!(overflow.Offset, 7);

        let mut align_overflow = tex_32;
        assert_eq!(place_detile_part(u64::MAX - 1, &mut align_overflow, 1, 4), None);
        assert_eq!(place_detile_part(u64::MAX - 10, &mut align_overflow, 32, 8_064), None);
    }

    fn synthetic_loaded_record(prefix: &[u8]) -> Record {
        Record {
            range: Range {
                kind: Kind::Whole,
                texinfo: 0,
                class: 0,
                desc: [0; 14],
                first: 0,
                size: prefix.len() as u64,
                cpu_read: false,
                shifted: false,
                content: None,
            },
            key: [0; 14],
            shown: None,
            shown_name: None,
            shown_whole: false,
            shown_hashes: None,
            target: 0,
            changes: VecDeque::new(),
            next_change: 0,
            short: false,
            again_failed: 0,
            cpu_slices: BTreeMap::new(),
            cpu_image: None,
            loaded: Some(Box::new(Loading {
                field: true,
                told: true,
                objects: 0,
                row_prefix: Some(Arc::from(prefix)),
                ramp: None,
                rebuilt_rows: None,
                object_epoch: 0,
                unsent: None,
                sent: false,
            })),
        }
    }

    fn insert_synthetic_loaded(prefix: &[u8]) -> u64 {
        with_mips(|m| insert(m, synthetic_loaded_record(prefix)))
    }

    #[test]
    fn sent_batch_marks_only_live_loaded_generations_and_releases_upload_once() {
        use std::sync::atomic::Ordering::Relaxed;

        let mut m = Mips::default();
        let pending = || {
            let (buffer, refs) = crate::pieces::test_support::counted_resource();
            let mut r = synthetic_loaded_record(&[1, 2, 3, 4]);
            r.loaded.as_mut().unwrap().unsent = Some(Unsent {
                buffer,
                base: std::ptr::null(),
                copies: Vec::new(),
                _pin: None,
            });
            (r, refs)
        };
        let (first, first_refs) = pending();
        let first = insert(&mut m, first);
        let (second, second_refs) = pending();
        let second = insert(&mut m, second);
        let (reused, reused_refs) = pending();
        let old = insert(&mut m, reused);
        let (at, generation) = parts(old).unwrap();
        m.slots[at as usize].generation = generation + 1;
        let current = handle_of(at, generation + 1);
        let mut ordinary = synthetic_loaded_record(&[]);
        ordinary.loaded = None;
        let ordinary = insert(&mut m, ordinary);

        mark_sent(&mut m, &[]);
        for refs in [first_refs, second_refs, reused_refs] {
            assert_eq!(refs.load(Relaxed), 1);
        }
        mark_sent(&mut m, &[ordinary, 0, first, old, second, first]);
        for handle in [first, second] {
            let loading = record(&mut m, handle).unwrap().loaded.as_ref().unwrap();
            assert!(loading.sent);
            assert!(loading.unsent.is_none());
        }
        assert_eq!(first_refs.load(Relaxed), 0);
        assert_eq!(second_refs.load(Relaxed), 0);
        assert!(record(&mut m, ordinary).unwrap().loaded.is_none());
        assert_eq!(reused_refs.load(Relaxed), 1);
        let loading = record(&mut m, current).unwrap().loaded.as_ref().unwrap();
        assert!(!loading.sent);
        assert!(loading.unsent.is_some());

        mark_sent(&mut m, &[current, current]);
        assert!(record(&mut m, current).unwrap().loaded.as_ref().unwrap().sent);
        assert_eq!(reused_refs.load(Relaxed), 0);
    }

    #[test]
    fn rebuilt_rows_cover_a_request_longer_than_the_texture() {
        let handle = insert_synthetic_loaded(&[1, 2, 3, 4]);
        let rows: Arc<[u8]> = Arc::from([5, 6, 7, 8]);
        with_mips(|m| {
            let l = record(m, handle).unwrap().loaded.as_mut().unwrap();
            l.row_prefix = None;
            l.rebuilt_rows = Some(Snapshot { bytes: rows.clone(), stale: false });
        });
        assert!(Arc::ptr_eq(&row_memory(handle, 8).unwrap(), &rows));
        field_names(handle, false);
    }

    #[test]
    fn readbacks_during_object_creation_are_not_cached() {
        let handle = insert_synthetic_loaded(&[1, 2, 3, 4]);
        with_mips(|m| {
            let l = record(m, handle).unwrap().loaded.as_mut().unwrap();
            l.row_prefix = None;
            l.objects = 1;
        });
        let ramp: Arc<[u8]> = Arc::from([5, 6, 7, 8]);
        assert!(Arc::ptr_eq(&ramp_image(handle, || Some(ramp.clone())).unwrap(), &ramp));
        assert_eq!(&*row_memory_with(handle, 4, || Some(vec![9; 4])).unwrap(), &[9; 4]);
        // A refused object releases its reference without invalidating snapshots.
        object_gone(handle);
        assert!(ramp_image(handle, || None).is_none());
        assert!(row_memory_with(handle, 4, || None).is_none());
        field_names(handle, false);
    }

    #[test]
    fn tight_upload_matches_tight_across_alignments_and_tails() {
        #[repr(align(32))]
        struct Aligned([u8; 3 * 256]);
        let data = Aligned(std::array::from_fn(|i| (i % 251) as u8));
        let base = data.0.as_ptr();
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        footprint.Footprint.Depth = 1;
        footprint.Footprint.RowPitch = 256;
        let parts = [(0, footprint)];
        for row_bytes in [64, 212, 12] {
            // SAFETY: the immutable buffer holds three full pitches, each wider than the row.
            unsafe {
                assert_eq!(
                    tight_upload(base, &parts, 3, row_bytes),
                    tight(base, &parts, 3, row_bytes),
                    "row_bytes={row_bytes}",
                );
            }
        }
    }

    fn promote_synthetic(handle: u64) {
        with_mips(|m| {
            let l = record(m, handle).unwrap().loaded.as_mut().unwrap();
            l.objects += 1;
            l.object_epoch += 1;
            l.promoted();
        });
    }

    #[test]
    fn promoted_preserves_row_prefix_as_stale_fallback_until_idle_rebuild() {
        let handle = insert_synthetic_loaded(&[1; 4]);
        let prefix = placed_row_prefix(handle, 4).unwrap();
        assert!(Arc::ptr_eq(&row_memory(handle, 4).unwrap(), &prefix));
        assert!(with_mips(|m| record(m, handle).unwrap().loaded.as_ref().unwrap().rebuilt_rows.is_none()));
        promote_synthetic(handle);
        assert!(placed_row_prefix(handle, 4).is_none());
        assert!(Arc::ptr_eq(&row_memory(handle, 4).unwrap(), &prefix));
        object_gone(handle);
        assert_rows_rebuilt(handle);
        field_names(handle, false);
    }

    fn assert_rows_rebuilt(handle: u64) {
        let mut built = false;
        let fresh = row_memory_with(handle, 4, || {
            built = true;
            Some(vec![8; 4])
        })
        .unwrap();
        assert!(built);
        assert_eq!(&*fresh, &[8; 4]);
        assert!(Arc::ptr_eq(&row_memory_with(handle, 4, || panic!("expected cached rows")).unwrap(), &fresh));
    }

    fn assert_ramp_rebuilt(handle: u64) {
        let fresh: Arc<[u8]> = Arc::from([7; 4]);
        let mut built = false;
        let got = ramp_image(handle, || {
            built = true;
            Some(fresh.clone())
        })
        .unwrap();
        assert!(built);
        assert!(Arc::ptr_eq(&got, &fresh));
    }

    #[test]
    fn failed_readback_retains_snapshots_when_idle_or_after_promotion() {
        let handle = insert_synthetic_loaded(&[1; 8]);
        with_mips(|m| record(m, handle).unwrap().loaded.as_mut().unwrap().row_prefix = None);
        let ramp = ramp_image(handle, || Some(Arc::from([5; 4]))).unwrap();
        let rows = row_memory_with(handle, 4, || Some(vec![6; 4])).unwrap();
        promote_synthetic(handle);
        object_gone(handle);
        for promote in [false, true] {
            let mut attempts = 0;
            let mut fail = || {
                attempts += 1;
                if promote {
                    promote_synthetic(handle);
                    object_gone(handle);
                }
            };
            let image = ramp_image(handle, || {
                fail();
                None
            });
            let prefix = row_memory_with(handle, 4, || {
                fail();
                None
            });
            assert_eq!(attempts, 2);
            assert!(Arc::ptr_eq(&image.unwrap(), &ramp));
            assert!(Arc::ptr_eq(&prefix.unwrap(), &rows));
            assert!(row_memory_with(handle, 8, || None).is_none());
        }
        field_names(handle, false);
    }

    #[test]
    fn failed_readback_cannot_recover_a_released_handle() {
        for ramp in [true, false] {
            let handle = insert_synthetic_loaded(&[1; 4]);
            with_mips(|m| record(m, handle).unwrap().loaded.as_mut().unwrap().row_prefix = None);
            ramp_image(handle, || Some(Arc::from([5; 4]))).unwrap();
            row_memory_with(handle, 4, || Some(vec![6; 4])).unwrap();
            promote_synthetic(handle);
            object_gone(handle);
            let result = if ramp {
                ramp_image(handle, || {
                    field_names(handle, false);
                    None
                })
            } else {
                row_memory_with(handle, 4, || {
                    field_names(handle, false);
                    None
                })
            };
            assert!(result.is_none());
            assert!(!is_loaded(handle));
        }
    }

    #[test]
    fn promoted_snapshot_lifecycle_without_device() {
        let handle = insert_synthetic_loaded(&[1, 2, 3, 4]);
        with_mips(|m| record(m, handle).unwrap().loaded.as_mut().unwrap().row_prefix = None);
        let promote = || promote_synthetic(handle);
        let cached = |ramp: &Arc<[u8]>, rows: &Arc<[u8]>| {
            assert!(Arc::ptr_eq(&ramp_image(handle, || panic!("expected cache hit")).unwrap(), ramp));
            assert!(Arc::ptr_eq(&row_memory_with(handle, 4, || panic!("expected cache hit")).unwrap(), rows));
        };
        let ramp = ramp_image(handle, || Some(Arc::from([5; 4]))).unwrap();
        let rows = row_memory_with(handle, 4, || Some(vec![6; 4])).unwrap();
        // No idle read between the first release and the next promotion.
        promote();
        object_gone(handle);
        promote();
        cached(&ramp, &rows);
        object_gone(handle);
        let fresh_ramp = ramp_image(handle, || Some(Arc::from([7; 4]))).unwrap();
        assert_eq!(&*fresh_ramp, &[7; 4]);
        let fresh_rows = row_memory_with(handle, 4, || Some(vec![8; 4])).unwrap();
        assert_eq!(&*fresh_rows, &[8; 4]);
        cached(&fresh_ramp, &fresh_rows);

        promote();
        promote();
        cached(&fresh_ramp, &fresh_rows);
        object_gone(handle);
        cached(&fresh_ramp, &fresh_rows);
        object_gone(handle);
        assert_ramp_rebuilt(handle);
        assert_rows_rebuilt(handle);

        // Only the epoch distinguishes a completed promotion from an idle handle.
        let cycle = || {
            promote();
            object_gone(handle);
        };
        cycle();
        let stale = ramp_image(handle, || {
            cycle();
            Some(ramp.clone())
        })
        .unwrap();
        assert!(Arc::ptr_eq(&stale, &ramp));
        assert_ramp_rebuilt(handle);
        let stale = row_memory_with(handle, 4, || {
            cycle();
            Some(vec![9; 4])
        })
        .unwrap();
        assert_eq!(&*stale, &[9; 4]);
        assert_rows_rebuilt(handle);
        field_names(handle, false);
    }

    #[test]
    #[ignore = "requires a D3D12 host"]
    fn promoted_objects_keep_snapshots_until_last_release() {
        const LAYOUT_SHADER_RESOURCE: u32 = 6;
        const LAYOUT_COPY_DEST: u32 = 8;
        assert!(crate::host::host().is_some());
        let desc = [3, 0, 0, 0, 4, 0, 4, 1 | (1 << 16), 28, 1, 0, 0, 0, 0];
        let shape = crate::texevents::handle_shape(&desc, 0).unwrap();
        let layout = shape.layout();
        let pixels: Vec<u8> = (0..4 * 4 * 4).map(|i| (i * 5 + 3) as u8).collect();
        let mut tiled = vec![0; layout.size as usize];
        layout.tile(&mut tiled, 0, 0, &pixels, 16, pixels.len()).unwrap();
        let handle = hand_out_loaded(&Loaded {
            texture: 0x1001,
            desc,
            memory: tiled.as_ptr() as usize,
            size: layout.size,
            row_prefix_len: 16,
        });
        field_names(handle, true);

        assert_eq!(&*row_memory(handle, 16).unwrap(), &tiled[..16]);
        // Request more than the placement prefix to populate both sources.
        let mut rows = row_memory(handle, 32).unwrap();
        let mut ramp: Arc<[u8]> = Arc::from([1, 2, 3, 4]);
        ramp_image(handle, || Some(ramp.clone())).unwrap();
        for layout in [LAYOUT_SHADER_RESOURCE, LAYOUT_COPY_DEST] {
            for _ in 0..2 {
                assert!(matches!(object_asked(handle, &desc, layout), AtHandle::Loaded(..)));
            }
            assert!(placed_row_prefix(handle, 16).is_none());
            for _ in 0..2 {
                assert!(Arc::ptr_eq(&ramp_image(handle, || panic!("expected cache hit")).unwrap(), &ramp));
                assert!(Arc::ptr_eq(&row_memory(handle, 32).unwrap(), &rows));
                object_gone(handle);
            }
            let fresh: Arc<[u8]> = Arc::from([layout as u8; 4]);
            ramp = ramp_image(handle, || Some(fresh.clone())).unwrap();
            assert!(Arc::ptr_eq(&ramp, &fresh));
            assert!(Arc::ptr_eq(&ramp_image(handle, || panic!("expected cache hit")).unwrap(), &fresh));
            let rebuilt = row_memory(handle, 32).unwrap();
            assert!(!Arc::ptr_eq(&rows, &rebuilt));
            assert_eq!(&*rebuilt, &tiled[..32]);
            assert!(Arc::ptr_eq(&row_memory(handle, 32).unwrap(), &rebuilt));
            rows = rebuilt;
        }

        // Force a complete promotion between each reader's lookup and
        // publication, with no scheduler or GPU timing dependency.
        let promote = || {
            assert!(matches!(object_asked(handle, &desc, LAYOUT_SHADER_RESOURCE), AtHandle::Loaded(..)));
            object_gone(handle);
        };
        promote();
        let stale = ramp_image(handle, || {
            promote();
            Some(ramp.clone())
        })
        .unwrap();
        assert!(Arc::ptr_eq(&stale, &ramp));
        assert_ramp_rebuilt(handle);
        let stale = row_memory_with(handle, 32, || {
            promote();
            Some(vec![0xff; 32])
        })
        .unwrap();
        assert_eq!(&*stale, &[0xff; 32]);
        assert_eq!(&*row_memory(handle, 32).unwrap(), &tiled[..32]);
        field_names(handle, false);
    }
}

/// At the end of a place on this thread (`crate::streamed::placed`, with
/// the place's chunks, title addresses and bytes): the 4 KiB pages of the
/// streaming arena that lie wholly inside the ranges of the loaded
/// textures handed out on this thread since its last place, ranges that
/// touch taken as one, sorted and apart. A range is taken only while its
/// handle lives and when it lies inside one of the chunks and the arena;
/// the thread's notes go here whatever they were.
pub(crate) fn placed_pages(chunks: &[(usize, usize)]) -> Vec<(usize, usize)> {
    let notes = NOTES.with(|n| std::mem::take(&mut *n.borrow_mut()));
    if notes.is_empty() {
        return Vec::new();
    }
    // Consume each handle into its liveness snapshot in the same-sized
    // note buffer. Keep arena and chunk checks outside the handles lock.
    let checked: Vec<_> = with_mips(|m| {
        notes.into_iter().map(|(h, at, len)| {
            (record(m, h).is_ok_and(|r| r.loaded.is_some()), at, len)
        }).collect()
    });
    let mut ranges = Vec::with_capacity(checked.len());
    for (live, at, len) in checked {
        if !crate::pager::in_arena(at, len.max(1)) {
            add(OUTSIDE_ARENA, 1);
            add(OUTSIDE_BYTES, len as u64);
            continue;
        }
        if !live || !chunks.iter().any(|&(c, n)| at >= c && at + len <= c + n) {
            add(NOTES_UNUSED, 1);
            continue;
        }
        ranges.push((at, at + len));
    }
    add(SHARED_BYTES, whole_placed_pages(&mut ranges) as u64);
    ranges
}

/// Join before rounding so adjacent textures can cover a page together.
/// Return the bytes left on shared pages, counting overlaps only once.
fn whole_placed_pages(ranges: &mut Vec<(usize, usize)>) -> usize {
    const SMALL: usize = 4096;
    ranges.sort_unstable();
    ranges.dedup_by(|next, prev| {
        if next.0 > prev.1 {
            return false;
        }
        prev.1 = prev.1.max(next.1);
        true
    });
    let mut shared = 0;
    ranges.retain_mut(|(a, b)| {
        let noted = *b - *a;
        let Some(start) = a.checked_next_multiple_of(SMALL) else {
            shared += noted;
            return false;
        };
        *a = start;
        *b = *b / SMALL * SMALL;
        shared += noted - b.saturating_sub(*a);
        *a < *b
    });
    shared
}

#[cfg(test)]
mod placed_page_tests {
    use super::whole_placed_pages;

    #[test]
    fn adjacent_textures_cover_whole_pages_but_a_one_byte_gap_keeps_a_page_live() {
        let mut spans = vec![
            (8194, 12288), (3000, 8193), (0, 100), (16384, 20480),
            (100, 3000), (500, 550), (3000, 8193), (20480, 20480),
        ];
        let original = spans.as_ptr();
        assert_eq!(whole_placed_pages(&mut spans), 4095);
        assert_eq!(spans, [(0, 8192), (16384, 20480)]);
        assert_eq!(spans.as_ptr(), original);
    }

    #[test]
    fn partial_tail_cannot_round_past_the_address_space() {
        let mut spans = vec![(usize::MAX - 2, usize::MAX), (1, 4096)];
        assert_eq!(whole_placed_pages(&mut spans), 4097);
        assert!(spans.is_empty());
        assert_eq!(whole_placed_pages(&mut spans), 0);
    }

    /// cargo test -p larp-gpu --lib placed_page_cost -- --ignored --nocapture
    #[test]
    #[ignore = "CPU microbenchmark"]
    fn placed_page_cost() {
        for stride in [2048, 8192] {
            let input: Vec<_> = (0..2048).rev().map(|i| (i * stride, i * stride + 4096)).collect();
            let mut cases = vec![input; 128];
            let start = std::time::Instant::now();
            for spans in &mut cases {
                std::hint::black_box(whole_placed_pages(spans));
            }
            eprintln!("128 batches stride={stride} {:?}", start.elapsed());
            std::hint::black_box(cases);
        }
    }
}

/// Bytes of loaded textures' pages given up since the start ([`given_up`]),
/// in every build.
static GIVEN_UP: AtomicU64 = AtomicU64::new(0);

/// The pages [`placed_pages`] gave were given up to the system: `discarded`
/// bytes by `DiscardVirtualMemory`, `reset` by `MEM_RESET`, `refused` by
/// neither (said once).
pub(crate) fn given_up(discarded: u64, reset: u64, refused: u64) {
    GIVEN_UP.fetch_add(discarded + reset, Relaxed);
    add(DISCARDED_BYTES, discarded);
    add(RESET_BYTES, reset);
    if refused > 0 {
        premise(NOT_GIVEN, || format!("{refused:#x} bytes of loaded textures' pages the system would not take back"));
    }
}

/// [`GIVEN_UP`].
pub(crate) fn given_up_bytes() -> u64 {
    GIVEN_UP.load(Relaxed)
}

/// The premises ([`premise`]): a handle not known (not of a handle's
/// shape, or never handed out); used after its release; a view or object
/// of another description than the handle's; bytes landing past a
/// buffer, at a handle, or twice in a buffer (requests that overlap); a
/// buffer never completed; a level's place in the layout disagreeing with a read
/// or a loaded texture's bytes; a read or issue with no change open; a
/// handle of one kind used as the other; an object at a loaded handle in a
/// layout that writes; a loaded handle's object mapped; a texture view or
/// object in the streaming arena; a CPU reader's texture with an object; a
/// level not read back; pages the system would not take back; of the kept
/// textures (module comment): a mip texture with no name; a name found
/// with another description; a read of a change answered from the store; a
/// piece detiled again that differs from what filled the found texture; no
/// budget reported for the card.
const UNKNOWN: usize = 0;
const STALE: usize = 1;
const OTHER_DESC: usize = 2;
const OUTSIDE: usize = 3;
const UNLANDED: usize = 4;
const PLACE: usize = 5;
const NO_CHANGE: usize = 6;
const OTHER_KIND: usize = 7;
const LAYOUT: usize = 8;
const MAPPED: usize = 9;
const ARENA: usize = 10;
const READ_OBJECT: usize = 11;
const NOT_READ: usize = 12;
const NOT_GIVEN: usize = 13;
const KEPT_UNNAMED: usize = 14;
const KEPT_OTHER_DESC: usize = 15;
const KEPT_READ: usize = 16;
const KEPT_DIFFERENT: usize = 17;
const KEPT_NO_BUDGET: usize = 18;
const PREMISES: usize = 19;
const PREMISE_NAMES: [&str; PREMISES] = [
    "a handle not known",
    "a handle used after its release",
    "a view or an object of another description than the handle's",
    "bytes landing past a transient buffer, at a handle, or twice in a buffer",
    "a buffer never completed (a view of levels whose reads have not landed, a release with reads to land, a failed read)",
    "a level's place in the layout disagreeing with a read's or a loaded texture's bytes or size",
    "a read or an issue with no change open",
    "a handle of one kind used as the other (a mip handle's call with a loaded handle, or the reverse)",
    "a resource object at a loaded handle asked for in a layout that writes",
    "a loaded handle's resource object mapped",
    "a texture view or object in a resource's chunk of the streaming arena (must be none: loaded textures are at their handles)",
    "a CPU reader's loaded texture with a resource object (its state is the title's lists')",
    "a loaded texture's level not read back",
    "loaded textures' pages the system would not take back",
    "a mip texture with no name (no file record for its texinfo, or the texinfo before its file's table): never kept",
    "a name found in the store with another description than the change's (the name does not name one texture)",
    "a read made for a change answered from the store",
    "a piece of a found texture detiled again differs from what filled it (LARP_KEPT_CHECK; expected 0)",
    "no budget reported for the card's memory (nothing is kept)",
];
/// Since the start, in every build.
static WRONG: [AtomicU64; PREMISES] = [const { AtomicU64::new(0) }; PREMISES];

/// A premise of the design found wrong: counted, said once per kind (with
/// `what`), in every build.
fn premise(kind: usize, what: impl FnOnce() -> String) {
    if WRONG[kind].fetch_add(1, Relaxed) == 0 {
        tracing::warn!(
            "mip handles: a premise is wrong: {}: {} (said once; counted in the line \"mip handles: premises\")",
            PREMISE_NAMES[kind],
            what()
        );
    }
}

/// The handles left short of levels (module comment, "Levels that did not
/// arrive"), since the start, in every build: those a completed change
/// found short; of them, those a later change filled (by its reads or with
/// a texture of the store) and those a drop to the levels shown ended; the
/// changes that asked for missing levels again and did not bring them; the
/// handles short now.
const SHORT_FOUND: usize = 0;
const SHORT_FILLED: usize = 1;
const SHORT_DROPPED: usize = 2;
const SHORT_AGAIN_FAILED: usize = 3;
const SHORT_NOW: usize = 4;
const SHORT_COUNTS: usize = 5;
static SHORT: [AtomicU64; SHORT_COUNTS] = [const { AtomicU64::new(0) }; SHORT_COUNTS];

/// Whether one of `counts` is not what the line said last (`said`, which
/// has them from now on). Each is compared: the release of a short handle
/// moves the last one alone.
fn short_moved(said: &[AtomicU64; SHORT_COUNTS], counts: [u64; SHORT_COUNTS]) -> bool {
    said.iter().zip(counts).fold(false, |moved, (said, n)| moved | (said.swap(n, Relaxed) != n))
}

/// The periodic line's sentence of [`SHORT`]'s counts.
fn short_line(counts: [u64; SHORT_COUNTS]) -> String {
    format!(
        "mip handles: {} textures were left without levels their reads were to bring since the start (a read or an \
         upload that failed); {} of them got the levels from a later read and {} were dropped by the title to the \
         levels they showed; {} reads that asked for missing levels again did not bring them; {} lack levels now",
        counts[SHORT_FOUND], counts[SHORT_FILLED], counts[SHORT_DROPPED], counts[SHORT_AGAIN_FAILED], counts[SHORT_NOW],
    )
}

// Per-frame counts (diagnostics builds).
const HANDED_WHOLE: usize = 0;
const HANDED_IN_PLACE: usize = 1;
const GROWN: usize = 2;
const SHRUNK: usize = 3;
const RELEASED: usize = 4;
const READS: usize = 5;
const READ_BYTES: usize = 6;
const DETILED_BYTES: usize = 7;
#[cfg(feature = "diagnostics")]
const CARD_COPIES: usize = 8;
#[cfg(feature = "diagnostics")]
const CARD_BYTES: usize = 9;
const VIEWS: usize = 10;
const VIEWS_DEVICE: usize = 11;
const EXCHANGED: usize = 12;
const SLOTS_REMADE: usize = 13;
const OBJECTS_ASKED: usize = 14;
const NO_UPLOAD: usize = 15;
const NOT_DETILED: usize = 16;
const LOADED_HANDED: usize = 17;
const LOADED_RELEASED: usize = 18;
const LOADED_BYTES: usize = 19;
const UNNAMED: usize = 20;
const OBJECTS_MADE: usize = 21;
const IMAGES_UPLOAD: usize = 22;
const IMAGES_CARD: usize = 23;
const WAIT_US: usize = 24;
const DISCARDED_BYTES: usize = 25;
const RESET_BYTES: usize = 26;
const SHARED_BYTES: usize = 27;
const OUTSIDE_ARENA: usize = 28;
const OUTSIDE_BYTES: usize = 29;
const NOTES_UNUSED: usize = 30;
const FROM_SHOWN: usize = 31;
const FROM_KEPT: usize = 32;
const NOT_FOUND: usize = 33;
const READS_SAVED: usize = 34;
const READ_BYTES_SAVED: usize = 35;
const KEPT_ENTERED: usize = 36;
const DROPPED: usize = 37;
const DROPPED_BYTES: usize = 38;
const SUPERSEDED: usize = 39;
const NOT_INDEXED: usize = 40;
const CHECK_COMPARED: usize = 41;
const CHECK_DIFFERENT: usize = 42;
const CHECK_UNCOMPARED: usize = 43;
const COARSER_RETIRED: usize = 44;
const COUNTS: usize = 45;

static FRAME: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
#[cfg(all(windows, feature = "diagnostics"))]
static FOOTPRINT_REUSE: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

#[inline]
fn add(i: usize, n: u64) {
    #[cfg(feature = "diagnostics")]
    FRAME[i].fetch_add(n, Relaxed);
    #[cfg(not(feature = "diagnostics"))]
    let _ = (i, n, &FRAME);
}

/// The drain made `n` slots showing a handle again (`Host::texture_send`).
pub(crate) fn remade(n: u64) {
    add(SLOTS_REMADE, n);
}

/// Formats the periodic mip-ahead skip line for [`line`] (`None` when nothing
/// was skipped since the last report).
fn ahead_skips_line(skips: AheadSkips) -> Option<String> {
    if !skips.any() {
        return None;
    }
    Some(format!(
        "mip handles: mip-ahead skipped since the last line: {} jobs for critical commit pressure \
         ({} before enqueue, {} on worker), {} dropped, {} already settled; \
         {} jobs for elevated streaming pressure ({} before enqueue, {} on worker)",
        skips.critical_total(),
        skips.critical_enqueue,
        skips.critical_worker,
        skips.dropped,
        skips.settled,
        skips.card_total(),
        skips.card_enqueue,
        skips.card_worker,
    ))
}

/// The periodic line, beside the allocator's (`crate::host`): in a
/// diagnostics build the handles' counts per frame and any worker mip-ahead
/// skips; in every build mip-ahead skips caused by critical commit or elevated streaming pressure
/// and the premises found wrong since the start, when one of the counts moved
/// since the line last said them, and likewise the handles left short of
/// levels ([`SHORT`]).
pub(crate) fn line(frames: f64) {
    let ahead_skips = AHEAD_SKIPS.take();
    #[cfg(feature = "diagnostics")]
    {
        let c: [f64; COUNTS] = std::array::from_fn(|i| FRAME[i].swap(0, Relaxed) as f64 / frames);
        let mb = |i: usize| c[i] / 1e6;
        #[cfg(windows)]
        if crate::texevents::reuse_mip_footprints() {
            let [builds, parts, fallback] = FOOTPRINT_REUSE.each_ref().map(|n| n.swap(0, Relaxed));
            if builds != 0 || parts != 0 || fallback != 0 {
                tracing::debug!(
                    "mip footprint reuse per frame: {:.2} cold batch builds, {:.2} parts without individual queries, {:.2} fallback individual queries",
                    builds as f64 / frames, parts as f64 / frames, fallback as f64 / frames,
                );
            }
        }
        if c.iter().any(|&n| n > 0.0) {
            let (live, buffers) = with_mips(|m| (m.slots.iter().filter(|s| s.record.is_some()).count(), m.buffers.len()));
            tracing::debug!(
                "mip handles per frame: handed out {:.2} whole, {:.2} in place; level sets grown {:.2}, shrunk {:.2}; \
                 released {:.2}; reads into transient buffers {:.2}, {:.2} MB; detiled {:.2} MB (reads with no upload \
                 memory {:.2}, slices not detiled {:.2}); card copies {:.1} subresources, {:.2} MB; views of handles \
                 {:.1}, through device 0x230 {:.2}; textures exchanged {:.2}, slots made again {:.1}; resource \
                 objects asked for at a handle {:.2}; now {live} handles, {buffers} buffers waiting for bytes",
                c[HANDED_WHOLE],
                c[HANDED_IN_PLACE],
                c[GROWN],
                c[SHRUNK],
                c[RELEASED],
                c[READS],
                mb(READ_BYTES),
                mb(DETILED_BYTES),
                c[NO_UPLOAD],
                c[NOT_DETILED],
                c[CARD_COPIES],
                mb(CARD_BYTES),
                c[VIEWS],
                c[VIEWS_DEVICE],
                c[EXCHANGED],
                c[SLOTS_REMADE],
                c[OBJECTS_ASKED],
            );
            let images = c[IMAGES_CARD].max(f64::MIN_POSITIVE);
            tracing::debug!(
                "loaded handles per frame: handed out {:.2}, released {:.2} ({:.2} named by nothing when made); detiled at the place {:.2} MB; resource objects made at a handle {:.2}; level images from upload memory {:.2}, read back from the card {:.2} (waited {:.3} ms each); pages given up {:.3} MB (discarded {:.3}, reset {:.3}); texture bytes on shared pages {:.3} MB; textures outside the arena {:.2} ({:.3} MB); noted textures not taken (released, or outside the place's chunks) {:.2}",
                c[LOADED_HANDED],
                c[LOADED_RELEASED],
                c[UNNAMED],
                mb(LOADED_BYTES),
                c[OBJECTS_MADE],
                c[IMAGES_UPLOAD],
                c[IMAGES_CARD],
                c[WAIT_US] / 1e3 / images,
                mb(DISCARDED_BYTES) + mb(RESET_BYTES),
                mb(DISCARDED_BYTES),
                mb(RESET_BYTES),
                mb(SHARED_BYTES),
                c[OUTSIDE_ARENA],
                mb(OUTSIDE_BYTES),
                c[NOTES_UNUSED],
            );
        }
        if crate::cardzones::times()
            && let Some([no_source, unavailable, zero_output, partial, complete, output_pieces]) =
                loaded_detile_probe::take_nonempty()
        {
            tracing::debug!(
                frames, no_source, unavailable, zero_output, partial, complete, output_pieces,
                "loaded texture placement detile window (output pieces before queue submission)"
            );
        }
        let (kept, kept_bytes, stored) = with_mips(|m| (m.store.kept.len(), m.store.kept_bytes, m.store.by_name.len()));
        let found = [FROM_SHOWN, FROM_KEPT, NOT_FOUND, KEPT_ENTERED, DROPPED, CHECK_COMPARED, CHECK_UNCOMPARED];
        if kept > 0 || found.iter().any(|&i| c[i] > 0.0) {
            let card = crate::cardmem::figures().map_or("not reported".to_owned(), |f| {
                let heaps = crate::texheap::bytes().map_or(String::new(), |[heaps, taken]| {
                    format!(
                        "; the host textures' heaps: {} MB, {} MB of them free ({} MB asked free by the budget now)",
                        heaps >> 20,
                        heaps.saturating_sub(taken) >> 20,
                        (f.used + f.reserve()).saturating_sub(f.target()) >> 20
                    )
                });
                format!(
                    "{} MB in use against a target of {} MB (a budget of {} MB, the reserve {} MB){heaps}",
                    f.used >> 20,
                    f.target() >> 20,
                    f.budget >> 20,
                    f.reserve() >> 20
                )
            });
            tracing::debug!(
                "kept mip textures per frame: changes answered from a shown texture {:.2}, from a kept one {:.2}, not \
                 found {:.2}; reads not made {:.2}, {:.2} MB; textures kept {:.2}, dropped for the limit {:.2} ({:.2} \
                 MB), kept ones replaced by a new texture of their name {:.2}, coarser kept ones retired for a finer set of \
                 their source {:.2}, new textures of a name shown elsewhere \
                 (not indexed) {:.2}; the check: pieces compared {:.1}, different {:.2} (expected 0), with nothing to \
                 compare {:.1}; now {kept} kept textures, {:.1} MB, {} shown; the card: {card}",
                c[FROM_SHOWN],
                c[FROM_KEPT],
                c[NOT_FOUND],
                c[READS_SAVED],
                mb(READ_BYTES_SAVED),
                c[KEPT_ENTERED],
                c[DROPPED],
                mb(DROPPED_BYTES),
                c[SUPERSEDED],
                c[COARSER_RETIRED],
                c[NOT_INDEXED],
                c[CHECK_COMPARED],
                c[CHECK_DIFFERENT],
                c[CHECK_UNCOMPARED],
                kept_bytes as f64 / 1e6,
                stored - kept,
            );
        }
        if ahead_skips.pressure_total() == 0
            && let Some(skip_line) = ahead_skips_line(ahead_skips)
        {
            tracing::debug!("{skip_line}");
        }
    }
    #[cfg(not(feature = "diagnostics"))]
    let _ = frames;
    if ahead_skips.pressure_total() > 0
        && let Some(skip_line) = ahead_skips_line(ahead_skips)
    {
        tracing::info!("{skip_line}");
    }
    // Said when a count moved since the line last said them: the counts
    // only rise, so their sum tells.
    static SAID: AtomicU64 = AtomicU64::new(0);
    let wrong: [u64; PREMISES] = std::array::from_fn(|i| WRONG[i].load(Relaxed));
    let sum: u64 = wrong.iter().sum();
    if sum != SAID.swap(sum, Relaxed) {
        let all: Vec<String> =
            wrong.iter().zip(PREMISE_NAMES).filter(|(n, _)| **n > 0).map(|(n, name)| format!("{name} {n}")).collect();
        tracing::warn!("mip handles: premises found wrong since the start (each said once): {}", all.join("; "));
    }
    // The handles left short of levels, when a count of them moved.
    static SHORT_SAID: [AtomicU64; SHORT_COUNTS] = [const { AtomicU64::new(0) }; SHORT_COUNTS];
    let short: [u64; SHORT_COUNTS] = std::array::from_fn(|i| SHORT[i].load(Relaxed));
    if short_moved(&SHORT_SAID, short) {
        tracing::info!("{}", short_line(short));
    }
}

#[cfg(test)]
mod make_ahead_tests {
    use std::cell::Cell;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::sync::{Arc, Weak};

    use crate::commit_pressure::CommitPressure;

    use super::{
        AheadEnqueue, AheadSkip, AheadSkipCounters, AheadSkips, ahead_card_hot_at, ahead_skips_line, enqueue_ahead,
        make_ahead_of,
        record_ahead_enqueue,
    };

    #[test]
    fn makes_a_live_unsettled_texture_once() {
        let live = Arc::new(5u32);
        let made = Cell::new(Vec::new());
        let ran = make_ahead_of(Arc::downgrade(&live), CommitPressure::Normal, false, |_| false, |v| made.set(vec![*v]));
        assert_eq!(ran, Ok(()));
        assert_eq!(made.take(), vec![5]);

        let calls = Cell::new(0);
        let tight = make_ahead_of(
            Arc::downgrade(&live),
            CommitPressure::Tight,
            false,
            |_| false,
            |_| calls.set(calls.get() + 1),
        );
        assert_eq!(tight, Ok(()));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn skips_a_texture_let_go_or_already_settled() {
        let calls = Cell::new(0);
        let skips = AheadSkipCounters::new();
        // Let go before a worker reached it: not upgraded, not made.
        let gone = Arc::downgrade(&Arc::new(1u32));
        let err = make_ahead_of(gone, CommitPressure::Normal, false, |_| false, |_| calls.set(calls.get() + 1))
            .expect_err("dropped target should skip");
        assert_eq!(err, AheadSkip::Dropped);
        skips.record_worker_skip(err);

        let never: Weak<u32> = Weak::new();
        let err = make_ahead_of(never, CommitPressure::Normal, false, |_| false, |_| calls.set(calls.get() + 1))
            .expect_err("empty weak should skip");
        assert_eq!(err, AheadSkip::Dropped);
        skips.record_worker_skip(err);

        // Made (or settled unmade) by another maker first.
        let settled = Arc::new(2u32);
        let err = make_ahead_of(
            Arc::downgrade(&settled),
            CommitPressure::Normal,
            false,
            |_| true,
            |_| calls.set(calls.get() + 1),
        )
        .expect_err("settled target should skip");
        assert_eq!(err, AheadSkip::Settled);
        skips.record_worker_skip(err);
        assert_eq!(calls.get(), 0);

        assert_eq!(
            skips.take(),
            AheadSkips { critical_enqueue: 0, critical_worker: 0, dropped: 2, settled: 1, ..AheadSkips::default() },
        );
        assert_eq!(skips.take(), AheadSkips::default());

        // Positive control: the same calls on a live, unsettled one make it under non-critical pressure.
        let live = Arc::new(3u32);
        for pressure in [CommitPressure::Normal, CommitPressure::Tight] {
            assert_eq!(
                make_ahead_of(Arc::downgrade(&live), pressure, false, |v| *v != 3, |_| calls.set(calls.get() + 1)),
                Ok(()),
            );
        }
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn a_weak_does_not_keep_the_texture_alive() {
        let strong = Arc::new(4u32);
        let weak = Arc::downgrade(&strong);
        drop(strong);
        assert_eq!(weak.strong_count(), 0);
        assert_eq!(
            make_ahead_of(weak, CommitPressure::Normal, false, |_| false, |_| panic!("a texture let go is never made")),
            Err(AheadSkip::Dropped),
        );
    }

    #[test]
    fn skips_under_critical_commit_pressure_without_touching_no_place_and_recovers() {
        let live = Arc::new(9u32);
        let skips = AheadSkipCounters::new();
        let no_place = AtomicU64::new(0);

        // Enqueue-side under Critical: unsettled target is skipped and counted without touching no_place.
        let push_calls = Cell::new(0);
        let outcome = enqueue_ahead(&live, false, CommitPressure::Critical, false, |_| {
            push_calls.set(push_calls.get() + 1);
            true
        });
        assert_eq!(outcome, AheadEnqueue::CriticalPressure);
        assert_eq!(push_calls.get(), 0);
        record_ahead_enqueue(outcome, &skips, Some(&no_place));
        assert_eq!(no_place.load(Relaxed), 0);

        // Decoy: already-settled target under Critical does not count as a pressure skip.
        let settled_outcome = enqueue_ahead(&live, true, CommitPressure::Critical, false, |_| {
            push_calls.set(push_calls.get() + 1);
            true
        });
        assert_eq!(settled_outcome, AheadEnqueue::Settled);
        assert_eq!(push_calls.get(), 0);
        record_ahead_enqueue(settled_outcome, &skips, Some(&no_place));
        assert_eq!(no_place.load(Relaxed), 0);

        // Queue full under non-critical pressure increments no_place, not critical skips.
        for pressure in [CommitPressure::Normal, CommitPressure::Tight] {
            let full_outcome = enqueue_ahead(&live, false, pressure, false, |_| false);
            assert_eq!(full_outcome, AheadEnqueue::NoPlace);
            record_ahead_enqueue(full_outcome, &skips, Some(&no_place));
        }
        assert_eq!(no_place.load(Relaxed), 2);

        // Worker-side under Critical: drops Weak before upgrade/settled/make and records worker skip.
        let settled_checks = Cell::new(0);
        let make_calls = Cell::new(0);
        let worker_err = make_ahead_of(
            Arc::downgrade(&live),
            CommitPressure::Critical,
            false,
            |_| {
                settled_checks.set(settled_checks.get() + 1);
                false
            },
            |_| make_calls.set(make_calls.get() + 1),
        )
        .expect_err("critical pressure must skip on worker");
        assert_eq!(worker_err, AheadSkip::CriticalPressure);
        assert_eq!(Arc::weak_count(&live), 0);
        assert_eq!(settled_checks.get(), 0);
        assert_eq!(make_calls.get(), 0);
        skips.record_worker_skip(worker_err);

        // Recovery under Tight and Normal: enqueues and runs make without incrementing skips or no_place.
        let mut recovered = Vec::new();
        for pressure in [CommitPressure::Tight, CommitPressure::Normal] {
            let outcome = enqueue_ahead(&live, false, pressure, false, |weak| {
                recovered.push(weak);
                true
            });
            assert_eq!(outcome, AheadEnqueue::Queued);
            record_ahead_enqueue(outcome, &skips, Some(&no_place));
            let weak = recovered.pop().expect("job queued once pressure recovered");
            assert_eq!(
                make_ahead_of(weak, pressure, false, |_| false, |_| make_calls.set(make_calls.get() + 1)),
                Ok(()),
            );
        }
        assert_eq!(make_calls.get(), 2);
        assert_eq!(no_place.load(Relaxed), 2);
        assert_eq!(
            skips.take(),
            AheadSkips { critical_enqueue: 1, critical_worker: 1, dropped: 0, settled: 0, ..AheadSkips::default() },
        );
    }

    #[test]
    fn critical_pressure_skip_releases_weak_ref_and_does_not_block_worker_queue() {
        let item = Arc::new(11u32);
        let skips = AheadSkipCounters::new();
        let mut queue: VecDeque<Weak<u32>> = VecDeque::with_capacity(1);
        let push_bounded = |queue: &mut VecDeque<Weak<u32>>, weak| {
            if queue.len() >= 1 {
                return false;
            }
            queue.push_back(weak);
            true
        };

        assert_eq!(
            enqueue_ahead(&item, false, CommitPressure::Normal, false, |weak| push_bounded(&mut queue, weak)),
            AheadEnqueue::Queued,
        );
        assert_eq!(Arc::weak_count(&item), 1);
        assert_eq!(
            enqueue_ahead(&item, false, CommitPressure::Normal, false, |weak| push_bounded(&mut queue, weak)),
            AheadEnqueue::NoPlace,
        );

        let queued = queue.pop_front().expect("queued job");
        let calls = Cell::new(0);
        let err = make_ahead_of(queued, CommitPressure::Critical, false, |_| false, |_| calls.set(calls.get() + 1))
            .expect_err("critical pressure must skip queued job");
        assert_eq!(err, AheadSkip::CriticalPressure);
        skips.record_worker_skip(err);
        assert_eq!(Arc::weak_count(&item), 0);
        assert_eq!(calls.get(), 0);
        assert!(queue.is_empty());

        assert_eq!(
            enqueue_ahead(&item, false, CommitPressure::Tight, false, |weak| push_bounded(&mut queue, weak)),
            AheadEnqueue::Queued,
        );
        assert_eq!(Arc::weak_count(&item), 1);
        let fresh = queue.pop_front().expect("queued fresh job");
        assert_eq!(
            make_ahead_of(fresh, CommitPressure::Tight, false, |_| false, |_| calls.set(calls.get() + 1)),
            Ok(()),
        );
        assert_eq!(calls.get(), 1);
        assert_eq!(Arc::weak_count(&item), 0);

        assert_eq!(
            enqueue_ahead(&item, true, CommitPressure::Normal, false, |_| {
                panic!("settled texture should not be queued")
            }),
            AheadEnqueue::Settled,
        );
        assert_eq!(
            skips.take(),
            AheadSkips { critical_enqueue: 0, critical_worker: 1, dropped: 0, settled: 0, ..AheadSkips::default() },
        );
    }

    #[test]
    fn ahead_skips_line_formats_counts_and_stays_quiet_when_empty() {
        assert_eq!(ahead_skips_line(AheadSkips::default()), None);

        let counters = AheadSkipCounters::new();
        for _ in 0..3 {
            counters.record_enqueue_critical();
        }
        for _ in 0..2 {
            counters.record_worker_skip(AheadSkip::CriticalPressure);
        }
        for _ in 0..4 {
            counters.record_worker_skip(AheadSkip::Dropped);
        }
        for _ in 0..5 {
            counters.record_worker_skip(AheadSkip::Settled);
        }

        let snapshot = counters.take();
        assert_eq!(snapshot.critical_total(), 5);
        assert_eq!(
            ahead_skips_line(snapshot).as_deref(),
            Some(
                "mip handles: mip-ahead skipped since the last line: 5 jobs for critical commit pressure \
                 (3 before enqueue, 2 on worker), 4 dropped, 5 already settled; \
                 0 jobs for elevated streaming pressure (0 before enqueue, 0 on worker)"
            ),
        );
        assert_eq!(ahead_skips_line(counters.take()), None);

        let non_pressure = AheadSkips { critical_enqueue: 0, critical_worker: 0, dropped: 1, settled: 2, ..AheadSkips::default() };
        assert_eq!(non_pressure.critical_total(), 0);
        assert_eq!(
            ahead_skips_line(non_pressure).as_deref(),
            Some(
                "mip handles: mip-ahead skipped since the last line: 0 jobs for critical commit pressure \
                 (0 before enqueue, 0 on worker), 1 dropped, 2 already settled; \
                 0 jobs for elevated streaming pressure (0 before enqueue, 0 on worker)"
            ),
        );
    }

    #[test]
    fn mip_ahead_pressure_rollback_and_calm_fast_path() {
        let boundary = crate::cardmem::CARD_OVER_MOST;
        for level in 0..boundary {
            assert!(!ahead_card_hot_at(level, || panic!("calm path never needs the switch")));
        }
        for level in [boundary, boundary + 1, u32::MAX] {
            assert!(!ahead_card_hot_at(level, || false));
            assert!(ahead_card_hot_at(level, || true));
        }
    }

    #[test]
    fn elevated_streaming_pressure_skips_only_speculation_and_recovers() {
        let actual_queue: Vec<_> = (0..4).map(|_| Arc::new(8 * 1024 * 1024u64)).collect();
        let mandatory = &actual_queue[0];
        let skips = AheadSkipCounters::new();
        let mut ahead_queue = Vec::new();
        let bytes = Cell::new(0u64);
        for item in &actual_queue {
            let outcome = enqueue_ahead(item, false, CommitPressure::Normal, true, |_| {
                panic!("no speculative queue access under elevated streaming pressure")
            });
            assert_eq!(outcome, AheadEnqueue::CardPressure);
            record_ahead_enqueue(outcome, &skips, None);
        }
        // A job queued in a calm window is checked again by its worker.
        assert_eq!(
            enqueue_ahead(mandatory, false, CommitPressure::Normal, false, |weak| {
                ahead_queue.push(weak);
                true
            }),
            AheadEnqueue::Queued,
        );
        let err = make_ahead_of(ahead_queue.pop().unwrap(), CommitPressure::Normal, true, |_| false, |size| {
            bytes.set(bytes.get() + *size);
        }).expect_err("pressure rose after enqueue");
        assert_eq!(err, AheadSkip::CardPressure);
        skips.record_worker_skip(err);
        assert_eq!(bytes.get(), 0);
        // Actual title queue was not altered: its forced path can still make
        // all 4 jobs. This counts synthetic payload, not measured VRAM.
        for item in &actual_queue {
            bytes.set(bytes.get() + **item);
        }
        assert_eq!(bytes.get(), 32 * 1024 * 1024);
        let snapshot = skips.take();
        assert_eq!(snapshot, AheadSkips { card_enqueue: 4, card_worker: 1, ..AheadSkips::default() });
        assert_eq!(snapshot.pressure_total(), 5);
        assert!(ahead_skips_line(snapshot).unwrap().ends_with("5 jobs for elevated streaming pressure (4 before enqueue, 1 on worker)"));
        assert_eq!(skips.take(), AheadSkips::default());
        assert_eq!(
            make_ahead_of(Arc::downgrade(mandatory), CommitPressure::Tight, false, |_| false, |size| {
                bytes.set(bytes.get() + *size);
            }),
            Ok(()),
        );
        assert_eq!(bytes.get(), 40 * 1024 * 1024);
    }

    #[test]
    fn ahead_pool_workers_grow_with_the_processor() {
        for (cpus, want) in [(4, 1), (8, 2), (12, 3), (16, 4), (24, 4), (32, 4)] {
            let default_guard = crate::work_queue::low_cpu_guard_for(None, cpus);
            assert_eq!(super::ahead_pool_workers(cpus, default_guard), want, "default, cpus={cpus}");
            assert_eq!(super::ahead_pool_workers(cpus, true), want.min(2), "guard on, cpus={cpus}");
            assert_eq!(super::ahead_pool_workers(cpus, false), want, "guard off, cpus={cpus}");
        }
    }
}

#[cfg(test)]
mod store_content_tests {
    use super::*;
    use std::sync::Arc;

    struct FakeState {
        /// As `Hosted` has it: unset until its memory is asked for, then none if the host had none for it.
        bytes: std::sync::OnceLock<Option<u64>>,
        completed: std::sync::atomic::AtomicBool,
        leaving: bool,
    }

    #[derive(Clone)]
    struct FakeTexture(Arc<FakeState>);

    impl FakeTexture {
        fn made(bytes: u64) -> Self {
            Self(Arc::new(FakeState { bytes: Some(bytes).into(), completed: true.into(), leaving: false }))
        }

        fn leaving(bytes: u64) -> Self {
            Self(Arc::new(FakeState { bytes: Some(bytes).into(), completed: true.into(), leaving: true }))
        }

        fn unmade() -> Self {
            Self(Arc::new(FakeState { bytes: None::<u64>.into(), completed: false.into(), leaving: false }))
        }

        fn pending() -> Self {
            Self(Arc::new(FakeState { bytes: Default::default(), completed: false.into(), leaving: false }))
        }

        fn allocate(&self, bytes: u64) {
            self.0.bytes.set(Some(bytes)).expect("pending until now");
        }

        fn complete_copy(&self) {
            self.0.completed.store(true, Relaxed);
        }

        fn make(&self, bytes: u64) {
            self.allocate(bytes);
            self.complete_copy();
        }
    }

    impl StoreTexture for FakeTexture {
        fn same(&self, other: &Self) -> bool {
            Arc::ptr_eq(&self.0, &other.0)
        }

        fn unmade(&self) -> bool {
            matches!(self.0.bytes.get(), Some(None))
        }

        fn bytes(&self) -> Option<u64> {
            self.0.bytes.get().copied().flatten()
        }

        fn complete_for_reclaim(&self, _finished: u64) -> bool {
            self.0.completed.load(Relaxed) && self.bytes().is_some()
        }

        fn placement(&self) -> Option<&crate::texheap::Placement> {
            None
        }

        fn leaving(&self) -> bool {
            self.0.leaving
        }
    }

    fn name(path: u32, index: u32, first: u32) -> Name {
        Name { path, index, first }
    }

    fn enter(store: &mut Store<FakeTexture>, name: Name, texture: &FakeTexture, frame: u64) {
        enter_with_key(store, name, [0; 14], texture, frame);
    }

    fn enter_with_key(store: &mut Store<FakeTexture>, name: Name, key: [u32; 14], texture: &FakeTexture, frame: u64) {
        assert!(store.enter_at(name, key, texture, None, frame));
        assert_consistent(store);
    }

    fn release(store: &mut Store<FakeTexture>, name: Name, texture: &FakeTexture, frame: u64) {
        store.release_at(name, texture, frame, |_| {});
        assert_consistent(store);
    }

    /// A store with room to spare: nothing makes a coarser set go.
    fn roomy() -> Store<FakeTexture> {
        Store { limit: u64::MAX, ..Store::default() }
    }

    /// The content index is exactly the one `by_name`'s keys give, and the
    /// kept side agrees with the entries it names.
    fn assert_consistent(store: &Store<FakeTexture>) {
        let sorted = |index: &ContentIndex| {
            let mut sources: Vec<_> = index
                .0
                .iter()
                .map(|(&source, levels)| {
                    let mut levels = levels.to_vec();
                    levels.sort_unstable();
                    (source, levels)
                })
                .collect();
            sources.sort_unstable();
            sources
        };
        let mut rebuilt = ContentIndex::default();
        for &name in store.by_name.keys() {
            rebuilt.insert(name);
        }
        assert_eq!(sorted(&store.by_content), sorted(&rebuilt));
        let mut bytes = 0;
        for (&since, name) in &store.kept {
            let stored = &store.by_name[name];
            assert_eq!((stored.users, stored.since), (0, since), "{name:?}");
            bytes += stored.bytes;
        }
        assert_eq!(store.kept_bytes, bytes);
    }

    fn keep(store: &mut Store<FakeTexture>, name: Name, texture: &FakeTexture, frame: u64) {
        enter(store, name, texture, frame);
        release(store, name, texture, frame);
    }

    #[test]
    fn content_index_tracks_variants_and_removes_empty_sources() {
        let mut index = ContentIndex::default();
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        index.insert(coarse);
        index.insert(coarse);
        index.insert(fine);

        assert!(index.has_finer(coarse));
        assert!(!index.has_finer(fine));
        assert_eq!(index.0.get(&(3, 7)).unwrap().as_slice(), &[6, 2]);

        index.remove(fine);
        assert!(!index.has_finer(coarse));
        index.remove(coarse);
        assert!(!index.0.contains_key(&(3, 7)));
    }

    #[test]
    fn content_index_inline_boundary_and_spill_preserve_order_and_duplicates() {
        let mut index = ContentIndex::default();
        for first in [6, 2, 9, 0] {
            index.insert(name(3, 7, first));
        }
        let source = (3, 7);
        let levels = &index.0[&source];
        assert!(!levels.spilled());
        assert_eq!(levels.as_slice(), &[6, 2, 9, 0]);
        index.insert(name(3, 7, 2));
        assert!(!index.0[&source].spilled(), "duplicate must not spill");
        index.insert(name(3, 8, 1));
        index.insert(name(3, 7, 5));
        assert!(index.0[&source].spilled());
        assert_eq!(index.0[&source].as_slice(), &[6, 2, 9, 0, 5]);
        assert_eq!(index.finer(name(3, 7, 6)).collect::<Vec<_>>(), [2, 0, 5]);
        assert_eq!(index.finer(name(3, 8, 6)).collect::<Vec<_>>(), [1]);
        index.remove(name(3, 7, 9));
        index.remove(name(3, 7, 9));
        index.remove(name(3, 7, 0));
        index.insert(name(3, 7, 8));
        assert_eq!(index.0[&source].as_slice(), &[6, 2, 5, 8]);
        for first in [5, 6, 2, 8] {
            index.remove(name(3, 7, first));
        }
        assert!(!index.0.contains_key(&source));
        assert_eq!(index.0[&(3, 8)].as_slice(), &[1]);
    }

    #[test]
    fn spilling_the_content_index_does_not_change_pressure_retirement() {
        let mut store = roomy();
        let texture = FakeTexture::made(64);
        let live = FakeTexture::made(96);
        let another_description = FakeTexture::made(80);
        let other_source = FakeTexture::made(96);
        for first in [8, 6, 9, 7, 5] {
            keep(&mut store, name(3, 7, first), &texture, 10);
        }
        assert!(store.by_content.0[&(3, 7)].spilled());
        enter(&mut store, name(3, 7, 10), &live, 10);
        enter_with_key(&mut store, name(3, 7, 11), [1; 14], &another_description, 10);
        release(&mut store, name(3, 7, 11), &another_description, 10);
        keep(&mut store, name(3, 8, 12), &other_source, 10);
        assert_eq!(store.kept_bytes, 5 * 64 + 80 + 96);
        store.limit = 0;
        enter(&mut store, name(3, 7, 2), &FakeTexture::made(128), 11);
        assert_eq!(store.by_content.0[&(3, 7)].as_slice(), &[10, 11, 2]);
        assert_eq!(store.by_content.0[&(3, 8)].as_slice(), &[12]);
        assert_eq!(store.kept_bytes, 80 + 96);
        assert_eq!(store.deferred.len(), 5);
        assert!(store.going.iter().all(|g| g.1 == 11));
        assert_eq!(store.going.iter().map(|g| g.2).sum::<u64>(), 5 * 64);
        assert_consistent(&store);
    }

    /// Compare the previous vector index against production operations and
    /// requested retained capacity on one, four and eight variants per source.
    /// cargo test --locked --release -p larp-gpu --lib content_index_inline_component_bench -- --ignored --nocapture --test-threads=1
    #[test]
    #[ignore = "component benchmark; run release on a quiet machine"]
    fn content_index_inline_component_bench() {
        use std::{collections::hash_map::RandomState, hint::black_box, time::Instant};
        const SOURCES: usize = 4096;
        const REPEATS: usize = 12;
        const PAIRS: usize = 9;
        const LEVEL_ORDER: [u32; 8] = [7, 3, 6, 0, 9, 2, 8, 1];
        let hasher = RandomState::new();

        fn old_cycle(
            index: &mut HashMap<(u32, u32), Vec<u32>>,
            names: &[Name],
            probes: &[Name],
        ) -> usize {
            for n in names {
                let levels = index.entry((n.path, n.index)).or_default();
                if !levels.contains(&n.first) {
                    levels.push(n.first);
                }
            }
            let found = probes.iter().map(|n| index.get(&(n.path, n.index)).into_iter().flatten()
                .filter(|&&first| first < n.first).count()).sum();
            for n in names.iter().rev() {
                let key = (n.path, n.index);
                if let Some(levels) = index.get_mut(&key) {
                    levels.retain(|&f| f != n.first);
                    if levels.is_empty() {
                        index.remove(&key);
                    }
                }
            }
            found
        }
        fn new_cycle(index: &mut ContentIndex, names: &[Name], probes: &[Name]) -> usize {
            for &n in names {
                index.insert(n);
            }
            let found = probes.iter().map(|&n| index.finer(n).count()).sum();
            for &n in names.iter().rev() {
                index.remove(n);
            }
            found
        }

        println!("index entry value bytes: Vec={} inline={}", std::mem::size_of::<Vec<u32>>(),
                 std::mem::size_of::<ContentLevels>());
        for variants in [1, 4, 8] {
            let names: Vec<_> = (0..SOURCES as u32).flat_map(|source| {
                LEVEL_ORDER[..variants].iter().copied()
                    .chain([7]).map(move |first| name(3, source, first))
            }).collect();
            let probes: Vec<_> = (0..SOURCES as u32).map(|source| name(3, source, 8)).collect();
            let old = || -> (f64, usize) {
                let mut index = HashMap::with_capacity_and_hasher(SOURCES, hasher.clone());
                let start = Instant::now();
                let mut checksum = 0;
                for _ in 0..REPEATS {
                    checksum += black_box(old_cycle(&mut index, black_box(&names), black_box(&probes)));
                }
                let ns = start.elapsed().as_nanos() as f64 / (REPEATS * SOURCES) as f64;
                assert!(index.is_empty());
                (ns, checksum)
            };
            let new = || -> (f64, usize) {
                let mut index = ContentIndex(HashMap::with_capacity_and_hasher(SOURCES, hasher.clone()));
                let start = Instant::now();
                let mut checksum = 0;
                for _ in 0..REPEATS {
                    checksum += black_box(new_cycle(&mut index, black_box(&names), black_box(&probes)));
                }
                let ns = start.elapsed().as_nanos() as f64 / (REPEATS * SOURCES) as f64;
                assert!(index.0.is_empty());
                (ns, checksum)
            };
            let mut retained_old = HashMap::<_, Vec<u32>>::new();
            let mut retained_new = ContentIndex::default();
            for &n in &names {
                let levels = retained_old.entry((n.path, n.index)).or_default();
                if !levels.contains(&n.first) {
                    levels.push(n.first);
                }
                retained_new.insert(n);
            }
            let old_requests: usize = retained_old.values().map(|v| v.capacity() * std::mem::size_of::<u32>()).sum();
            let new_requests: usize = retained_new.0.values().filter(|v| v.spilled())
                .map(|v| v.capacity() * std::mem::size_of::<u32>()).sum();
            println!("{variants} variants: {SOURCES} sources, old per-source heap buffers={}, new={}, retained heap capacity bytes {old_requests} -> {new_requests}",
                retained_old.len(), retained_new.0.values().filter(|v| v.spilled()).count());
            drop(retained_old);
            drop(retained_new);
            let expected = LEVEL_ORDER[..variants].iter().filter(|&&f| f < 8).count()
                * SOURCES * REPEATS;
            let mut old_ns = [0.0; PAIRS];
            let mut new_ns = [0.0; PAIRS];
            for i in 0..PAIRS {
                let (a, b) = if i % 2 == 0 { (old(), new()) } else {
                    let b = new();
                    (old(), b)
                };
                assert_eq!((a.1, b.1), (expected, expected));
                old_ns[i] = a.0;
                new_ns[i] = b.0;
            }
            old_ns.sort_by(f64::total_cmp);
            new_ns.sort_by(f64::total_cmp);
            println!("{variants} variants: ns/source cycle old median {:.2} [{:.2}..{:.2}], new median {:.2} [{:.2}..{:.2}]",
                old_ns[PAIRS / 2], old_ns[0], old_ns[PAIRS - 1],
                new_ns[PAIRS / 2], new_ns[0], new_ns[PAIRS - 1]);
        }
    }

    /// Retained source index with 95% successful reads, 5% individual
    /// insert/remove operations. Every mutating source goes from one
    /// variant through the fifth (heap spill) and back to one, without
    /// deleting its index entry. Most sources have one to four stable levels.
    /// cargo test --locked --release -p larp-gpu --lib content_index_retained_churn_bench -- --ignored --nocapture --test-threads=1
    #[test]
    #[ignore = "component A/B; run release on a quiet machine"]
    fn content_index_retained_churn_bench() {
        use std::{collections::hash_map::RandomState, hint::black_box, time::Instant};
        const SOURCES: usize = 4096;
        const MUTATING: usize = 256;
        const CYCLES: usize = 4;
        const READS_PER_UPDATE: usize = 19;
        const PAIRS: usize = 7;

        #[derive(Clone, Copy)]
        enum Op {
            Read(Name),
            Insert(Name),
            Remove(Name),
        }

        // Every source remains present. Update the independent expected
        // number of levels as the deterministic workload is generated.
        let initial_count = |source: usize| if source < MUTATING { 1 } else { 1 + source % 4 };
        let initial: Vec<_> = (0..SOURCES).map(initial_count).collect();
        let initial_levels: Vec<_> = (0..SOURCES).flat_map(|source| {
            (0..initial_count(source) as u32).map(move |first| name(3, source as u32, first))
        }).collect();

        let mut counts = initial.clone();
        let mut expected = 0usize;
        let mut ops = Vec::new();
        for update in 0..MUTATING * 8 * CYCLES {
            let source = update % MUTATING;
            let phase = (update / MUTATING) % 8;
            if phase < 4 {
                ops.push(Op::Insert(name(3, source as u32, (phase + 1) as u32)));
                counts[source] += 1;
            } else {
                ops.push(Op::Remove(name(3, source as u32, (8 - phase) as u32)));
                counts[source] -= 1;
            }
            for read in 0..READS_PER_UPDATE {
                let source = (update * READS_PER_UPDATE * 113 + read * 113) % SOURCES;
                // All existing levels are finer than 10.
                ops.push(Op::Read(name(3, source as u32, 10)));
                expected += counts[source];
            }
        }
        assert_eq!(counts, initial);
        assert_eq!(expected, 393_984, "independent fixture checksum");
        assert_eq!(ops.len(), MUTATING * 8 * CYCLES * (READS_PER_UPDATE + 1));

        fn old_op(index: &mut HashMap<(u32, u32), Vec<u32>>, op: Op) -> usize {
            match op {
                Op::Read(n) => index.get(&(n.path, n.index)).into_iter().flatten()
                    .filter(|&&first| first < n.first).count(),
                Op::Insert(n) => {
                    let levels = index.entry((n.path, n.index)).or_default();
                    if !levels.contains(&n.first) {
                        levels.push(n.first);
                    }
                    0
                }
                Op::Remove(n) => {
                    let key = (n.path, n.index);
                    if let Some(levels) = index.get_mut(&key) {
                        levels.retain(|&first| first != n.first);
                        if levels.is_empty() {
                            index.remove(&key);
                        }
                    }
                    0
                }
            }
        }
        fn new_op(index: &mut ContentIndex, op: Op) -> usize {
            match op {
                Op::Read(n) => index.finer(n).count(),
                Op::Insert(n) => { index.insert(n); 0 }
                Op::Remove(n) => { index.remove(n); 0 }
            }
        }

        #[derive(Debug)]
        struct Storage {
            source_capacity: usize,
            /// Capacity times the key/value payload size, not actual
            /// hash-table bucket allocation or process RSS.
            bucket_payload_bytes: usize,
            heap_buffers: usize,
            heap_capacity_bytes: usize,
        }
        let old_storage = |index: &HashMap<(u32, u32), Vec<u32>>| Storage {
            source_capacity: index.capacity(),
            bucket_payload_bytes: index.capacity() * std::mem::size_of::<((u32, u32), Vec<u32>)>(),
            heap_buffers: index.values().filter(|v| v.capacity() > 0).count(),
            heap_capacity_bytes: index.values().map(|v| v.capacity() * std::mem::size_of::<u32>()).sum(),
        };
        let new_storage = |index: &ContentIndex| Storage {
            source_capacity: index.0.capacity(),
            bucket_payload_bytes: index.0.capacity() * std::mem::size_of::<((u32, u32), ContentLevels)>(),
            heap_buffers: index.0.values().filter(|v| v.spilled()).count(),
            heap_capacity_bytes: index.0.values().filter(|v| v.spilled())
                .map(|v| v.capacity() * std::mem::size_of::<u32>()).sum(),
        };
        fn show(label: &str, before: Storage, after: Storage) {
            println!("{label}: usable map slots {} -> {}; slot payload model {} -> {} B; allocated level buffers {} -> {}; retained level capacity {} -> {} B",
                before.source_capacity, after.source_capacity,
                before.bucket_payload_bytes, after.bucket_payload_bytes,
                before.heap_buffers, after.heap_buffers,
                before.heap_capacity_bytes, after.heap_capacity_bytes);
        }
        let hasher = RandomState::new();
        let old = |report| -> f64 {
            let mut index = HashMap::with_capacity_and_hasher(SOURCES, hasher.clone());
            for &n in &initial_levels {
                old_op(&mut index, Op::Insert(n));
            }
            let before = old_storage(&index);
            let start = Instant::now();
            let checksum: usize = black_box(&ops).iter().copied().map(|op| old_op(&mut index, op)).sum();
            let ns = start.elapsed().as_nanos() as f64 / ops.len() as f64;
            assert_eq!(checksum, expected);
            assert_eq!(index.len(), SOURCES);
            for (source, &count) in initial.iter().enumerate() {
                let levels = &index[&(3, source as u32)];
                assert!(levels.iter().copied().eq(0..count as u32));
            }
            if report { show("vector", before, old_storage(&index)); }
            ns
        };
        let new = |report| -> f64 {
            let mut index = ContentIndex(HashMap::with_capacity_and_hasher(SOURCES, hasher.clone()));
            for &n in &initial_levels {
                new_op(&mut index, Op::Insert(n));
            }
            let before = new_storage(&index);
            let start = Instant::now();
            let checksum: usize = black_box(&ops).iter().copied().map(|op| new_op(&mut index, op)).sum();
            let ns = start.elapsed().as_nanos() as f64 / ops.len() as f64;
            assert_eq!(checksum, expected);
            assert_eq!(index.0.len(), SOURCES);
            for (source, &count) in initial.iter().enumerate() {
                let levels = &index.0[&(3, source as u32)];
                assert!(levels.iter().copied().eq(0..count as u32));
            }
            if report { show("inline", before, new_storage(&index)); }
            ns
        };
        let mut old_ns = [0.0; PAIRS];
        let mut new_ns = [0.0; PAIRS];
        for i in 0..PAIRS {
            if i % 2 == 0 {
                (old_ns[i], new_ns[i]) = (old(i == 0), new(i == 0));
            } else {
                new_ns[i] = new(false);
                old_ns[i] = old(false);
            }
        }
        old_ns.sort_by(f64::total_cmp);
        new_ns.sort_by(f64::total_cmp);
        println!("{SOURCES} retained sources, {} operations, checksum {expected}, ns/op old {:.2} [{:.2}..{:.2}] new {:.2} [{:.2}..{:.2}]",
            ops.len(), old_ns[PAIRS / 2], old_ns[0], old_ns[PAIRS - 1],
            new_ns[PAIRS / 2], new_ns[0], new_ns[PAIRS - 1]);
    }

    #[test]
    fn entering_finer_drops_only_coarser_kept_variants() {
        let mut store = Store::<FakeTexture>::default();
        let coarse_kept = name(3, 7, 6);
        let coarse_live = name(3, 7, 8);
        let fine = name(3, 7, 2);
        let coarse_kept_texture = FakeTexture::made(64);
        let coarse_live_texture = FakeTexture::made(96);
        let fine_texture = FakeTexture::made(128);

        keep(&mut store, coarse_kept, &coarse_kept_texture, 10);
        enter(&mut store, coarse_live, &coarse_live_texture, 11);
        assert_eq!(store.kept_bytes, 64);

        enter(&mut store, fine, &fine_texture, 12);

        assert!(!store.by_name.contains_key(&coarse_kept));
        assert!(store.by_name.contains_key(&coarse_live));
        assert!(store.by_name.contains_key(&fine));
        assert_eq!(store.kept_bytes, 0);
        assert!(store.kept.is_empty());
        assert_eq!(store.deferred.len(), 1);
        assert!(store.deferred[0].same(&coarse_kept_texture));
        assert_eq!(store.going.back().map(|&(_, frame, bytes)| (frame, bytes)), Some((12, 64)));
        assert!(store.by_content.has_finer(coarse_live));
        assert!(!store.by_content.has_finer(fine));
    }

    #[test]
    fn releasing_coarser_after_finer_exists_never_keeps_it() {
        let mut store = Store::<FakeTexture>::default();
        let fine = name(3, 7, 2);
        let coarse = name(3, 7, 6);
        let fine_texture = FakeTexture::made(128);
        let coarse_texture = FakeTexture::made(64);

        keep(&mut store, fine, &fine_texture, 20);
        enter(&mut store, coarse, &coarse_texture, 21);
        release(&mut store, coarse, &coarse_texture, 22);

        assert!(!store.by_name.contains_key(&coarse));
        assert_eq!(store.kept_bytes, 128);
        assert_eq!(store.kept.len(), 1);
        assert_eq!(store.deferred.len(), 1);
        assert!(store.deferred[0].same(&coarse_texture));
        assert_eq!(store.going.back().map(|&(_, frame, bytes)| (frame, bytes)), Some((22, 64)));
        assert!(store.by_content.has_finer(coarse));
        assert_eq!(store.by_content.0.get(&(3, 7)).unwrap().as_slice(), &[2]);
    }

    #[test]
    fn by_need_a_texture_released_after_the_look_takes_no_other_ones_place() {
        let trim = |store: &mut Store<FakeTexture>| store.trim_to_limit(|store, why| store.drop_oldest(1, why));
        for (by_need, left) in [(true, 2), (false, 1)] {
            let mut store = roomy();
            let (old, new) = (FakeTexture::made(64), FakeTexture::made(64));
            keep(&mut store, name(1, 0, 0), &old, 1);
            enter(&mut store, name(2, 0, 0), &new, 1);
            // The look left room for what was kept then, with the other one shown.
            (store.limit, store.ceiling, store.by_need, store.looks) = (64, 64, by_need, 1);
            store.release_at(name(2, 0, 0), &new, 1, trim);
            assert_eq!(store.kept.len(), left, "by need: {by_need}");
        }
    }

    const MIB: u64 = 1 << 20;

    /// A look by need in `frame` at a card whose streamed textures' heaps hold `taken` bytes in use,
    /// or, with a look made in `frame` already, a trim to its limit.
    fn look(store: &mut Store<FakeTexture>, frame: u64, pressure: crate::commit_pressure::CommitPressure, taken: u64) {
        let card = crate::cardmem::Figures { budget: 7000 * MIB, system: 7000 * MIB, used: 6500 * MIB };
        store.need.get_or_insert_default().reading =
            Some(super::by_need::Reading { held: [1500 * MIB, taken], placed: 0, block: 32 * MIB });
        let budget = || (Some(card), None, 1);
        store.trim_with_pressure(frame, pressure, budget, || 0, || None, |store, why| store.drop_oldest(frame, why));
        assert!(store.by_need);
    }

    /// What the last look left the kept side, below zero where the shown textures are short.
    fn left(store: &Store<FakeTexture>) -> i64 {
        assert!(store.ceiling == 0 || store.short == 0);
        assert_eq!(store.limit, kept_limit_under(store.ceiling, store.pressure));
        store.ceiling as i64 - store.short as i64
    }

    fn find(store: &mut Store<FakeTexture>, name: Name) -> FakeTexture {
        let (texture, _) = store.find(name, &[0; 14], 0).expect("in the store");
        assert_consistent(store);
        texture
    }

    #[test]
    fn by_need_a_release_after_the_look_pays_what_the_shown_textures_are_short_of_first() {
        use crate::commit_pressure::CommitPressure::{self, Critical, Normal, Tight};
        const TAKEN: u64 = 1700 * MIB;
        let mut probe = Store::<FakeTexture>::default();
        look(&mut probe, 1, Normal, TAKEN);
        let short = probe.short;
        assert!((probe.limit, probe.ceiling) == (0, 0) && short > 100, "past their room by {short}");
        // Textures shown at a look that leaves the kept side no room, then released in its frame: the limit
        // and the bytes kept after each.
        let releases = |pressure: CommitPressure, sizes_past_short: [i64; 3]| {
            let mut store = Store::<FakeTexture>::default();
            let mut path = 0;
            let shown = sizes_past_short.map(|size| {
                path += 1;
                let bytes = if path == 1 { short.checked_add_signed(size).unwrap() } else { size as u64 };
                let texture = FakeTexture::made(bytes);
                enter(&mut store, name(path, 0, 0), &texture, 1);
                (name(path, 0, 0), texture)
            });
            look(&mut store, 1, pressure, TAKEN);
            shown.map(|(name, texture)| {
                store.release_at(name, &texture, 1, |store| look(store, 1, pressure, TAKEN));
                (store.limit, store.kept_bytes)
            })
        };
        // The first one leaves the shown textures 10 bytes short; 40 of the second one's 50 are room.
        assert_eq!(releases(Normal, [-10, 50, 30]), [(0, 0), (40, 0), (70, 30)]);
        assert_eq!(releases(Tight, [-10, 50, 30]), [(0, 0), (20, 0), (35, 30)]);
        assert_eq!(releases(Critical, [-10, 50, 30]), [(0, 0); 3]);
        assert_eq!(releases(Critical, [10, 50, 30]), [(0, 0); 3]);
    }

    /// A texture found and released again and again in one frame leaves the ceiling where it was, at every
    /// commit pressure, also where its bytes are more than the ceiling holds.
    #[test]
    fn by_need_finding_and_releasing_one_texture_never_raises_the_ceiling() {
        use crate::commit_pressure::CommitPressure::{Critical, Normal, Tight};
        for pressure in [Normal, Tight, Critical] {
            for ceiling in [None, Some(10)] {
                let mut store = Store::<FakeTexture>::default();
                let one = name(1, 0, 0);
                keep(&mut store, one, &FakeTexture::made(32), 1);
                // (Critical pressure would drop it at the look, and does so at the end.)
                look(&mut store, 1, Normal, 1000 * MIB);
                store.pressure = pressure;
                if let Some(ceiling) = ceiling {
                    store.ceiling = ceiling;
                }
                store.limit = kept_limit_under(store.ceiling, pressure);
                let before = left(&store);
                for _ in 0..5 {
                    let texture = find(&mut store, one);
                    assert_eq!((left(&store), store.kept_bytes), (before - 32, 0), "{pressure:?}");
                    release(&mut store, one, &texture, 1);
                    assert_eq!((left(&store), store.kept_bytes), (before, 32), "{pressure:?}");
                }
                look(&mut store, 1, pressure, 1000 * MIB);
                assert_eq!(store.kept.len(), usize::from(pressure != Critical && ceiling.is_none()), "{pressure:?}");
            }
        }
    }

    /// No look has counted a texture that came after the last one: its release makes no room, and neither do
    /// finding and releasing it. From the next look on it counts as any other.
    #[test]
    fn by_need_a_texture_no_look_has_counted_makes_no_room() {
        use crate::commit_pressure::CommitPressure::{Critical, Normal, Tight};
        for pressure in [Normal, Tight, Critical] {
            let mut store = Store::<FakeTexture>::default();
            look(&mut store, 1, pressure, 1000 * MIB);
            let before = left(&store);
            let (new, late, later) = (name(1, 0, 0), name(2, 0, 0), name(3, 0, 0));
            enter(&mut store, new, &FakeTexture::made(32), 1);
            let texture = store.by_name[&new].hosted.clone();
            for _ in 0..3 {
                release(&mut store, new, &texture, 1);
                assert_eq!(left(&store), before, "{pressure:?}");
                find(&mut store, new);
                assert_eq!(left(&store), before - 32, "{pressure:?}");
            }

            // Made only after it entered: the look that finds it made may have read the heaps before that.
            let made_late = [late, later].map(|name| {
                let texture = FakeTexture::pending();
                enter(&mut store, name, &texture, 1);
                texture
            });
            look(&mut store, 2, pressure, 1000 * MIB);
            assert_eq!(store.unseen, Some(vec![late, later]));
            made_late.iter().for_each(|texture| texture.make(64));
            look(&mut store, 3, pressure, 1000 * MIB);
            assert_eq!(store.unseen, Some(vec![]));
            let before = left(&store);
            release(&mut store, late, &made_late[0], 3);
            assert_eq!(left(&store), before, "{pressure:?}");
            release(&mut store, new, &texture, 3);
            assert_eq!(left(&store), before + 32, "{pressure:?}: counted by the looks since");

            look(&mut store, 4, pressure, 1000 * MIB);
            let before = left(&store);
            release(&mut store, later, &made_late[1], 4);
            assert_eq!(left(&store), before + 64, "{pressure:?}: counted by the last look");
        }
    }

    /// A texture can enter long before its memory is made. One made only after a look, and released before the
    /// next one, was in no look's reading: it makes no room. One the host has no memory for never does.
    #[test]
    fn by_need_a_texture_still_pending_at_a_look_makes_no_room() {
        use crate::commit_pressure::CommitPressure::{Critical, Normal, Tight};
        for pressure in [Normal, Tight, Critical] {
            let mut store = Store::<FakeTexture>::default();
            look(&mut store, 1, pressure, 1000 * MIB);
            let (pending, failed) = (name(1, 0, 0), name(2, 0, 0));
            let textures = (FakeTexture::pending(), FakeTexture::unmade());
            enter(&mut store, pending, &textures.0, 1);
            enter(&mut store, failed, &textures.1, 1);
            look(&mut store, 2, pressure, 1000 * MIB);
            assert_eq!(store.unseen, Some(vec![pending]), "the other one is not waited for");
            let before = left(&store);
            textures.0.make(32);
            release(&mut store, pending, &textures.0, 2);
            assert_eq!((left(&store), store.kept_bytes), (before, 32), "{pressure:?}");
            release(&mut store, failed, &textures.1, 2);
            assert_eq!((left(&store), store.kept_bytes), (before, 32), "{pressure:?}");
        }
    }

    /// Textures that entered pending before the first look by need are followed from that look on.
    #[test]
    fn by_need_a_texture_from_before_the_first_look_counts_once_looks_have_seen_it() {
        let mut store = Store::<FakeTexture>::default();
        let textures = [name(1, 0, 0), name(2, 0, 0)].map(|name| (name, FakeTexture::pending()));
        for (name, texture) in &textures {
            enter(&mut store, *name, texture, 1);
        }
        assert_eq!(store.unseen, None, "nothing is listed before it");
        let look = |store: &mut Store<FakeTexture>, frame| {
            look(store, frame, crate::commit_pressure::CommitPressure::Normal, 1000 * MIB);
            left(store)
        };
        look(&mut store, 1);
        textures.iter().for_each(|(_, texture)| texture.make(32));
        let [(uncounted, first), (counted, second)] = &textures;
        let before = look(&mut store, 2);
        release(&mut store, *uncounted, first, 2);
        assert_eq!(left(&store), before, "the look may have read the heaps before it was made");
        let before = look(&mut store, 3);
        release(&mut store, *counted, second, 3);
        assert_eq!(left(&store), before + 32);
    }

    #[test]
    fn a_dropped_name_asked_for_again_is_told_once() {
        let mut store = roomy();
        let (one, other) = (name(1, 0, 0), name(2, 0, 0));
        keep(&mut store, one, &FakeTexture::made(64), 1);
        assert_eq!(store.drop_oldest(1, crate::cardmem::KeptDrop::Ceiling), Some(64));
        assert!(store.find(other, &[0; 14], 0).is_none());
        assert!(!store.dropped.is_empty(), "another name was asked for");
        assert!(store.find(one, &[0; 14], 0).is_none());
        assert!(store.dropped.is_empty());
    }

    #[test]
    fn superseding_leaving_coarser_does_not_double_count_retirement() {
        let mut store = Store::<FakeTexture>::default();
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::leaving(64);
        let fine_texture = FakeTexture::made(128);

        keep(&mut store, coarse, &coarse_texture, 30);
        enter(&mut store, fine, &fine_texture, 31);

        assert!(!store.by_name.contains_key(&coarse));
        assert_eq!(store.kept_bytes, 0);
        assert!(store.going.is_empty());
        assert_eq!(store.deferred.len(), 1);
        assert!(store.deferred[0].same(&coarse_texture));
    }

    #[test]
    fn replacing_same_name_defers_old_texture_without_duplicate_index_entry() {
        let mut store = Store::<FakeTexture>::default();
        let texture_name = name(3, 7, 6);
        let old_texture = FakeTexture::made(64);
        let new_texture = FakeTexture::made(96);

        keep(&mut store, texture_name, &old_texture, 40);
        enter(&mut store, texture_name, &new_texture, 41);

        assert_eq!(store.kept_bytes, 0);
        assert_eq!(store.deferred.len(), 1);
        assert!(store.deferred[0].same(&old_texture));
        assert_eq!(store.by_content.0.get(&(3, 7)).unwrap().as_slice(), &[6]);
        assert!(store.by_name.get(&texture_name).unwrap().hosted.same(&new_texture));
    }

    #[test]
    fn budget_eviction_removes_the_source_from_content_index() {
        let mut store = Store::<FakeTexture>::default();
        let texture_name = name(3, 7, 6);
        let texture = FakeTexture::made(64);
        keep(&mut store, texture_name, &texture, 50);

        assert_eq!(store.drop_oldest(51, crate::cardmem::KeptDrop::Target), Some(64));

        assert!(!store.by_content.0.contains_key(&(3, 7)));
        assert_eq!(store.kept_bytes, 0);
        assert_eq!(store.deferred.len(), 1);
        assert!(store.deferred[0].same(&texture));
    }

    #[test]
    fn release_ignores_a_different_texture_handle() {
        let mut store = Store::<FakeTexture>::default();
        let texture_name = name(3, 7, 6);
        let active = FakeTexture::made(64);
        let other = FakeTexture::made(64);

        enter(&mut store, texture_name, &active, 60);
        release(&mut store, texture_name, &other, 61);

        assert_eq!(store.by_name.get(&texture_name).unwrap().users, 1);
        assert_eq!(store.kept_bytes, 0);
        assert!(store.deferred.is_empty());
    }

    #[test]
    fn unmade_texture_is_not_found_and_release_removes_its_index() {
        let mut store = Store::<FakeTexture>::default();
        let texture_name = name(3, 7, 6);
        let unmade = FakeTexture::unmade();

        enter(&mut store, texture_name, &unmade, 70);
        assert!(store.find(texture_name, &[0; 14], 0).is_none());
        release(&mut store, texture_name, &unmade, 71);

        assert!(!store.by_name.contains_key(&texture_name));
        assert!(!store.by_content.0.contains_key(&(3, 7)));
        assert_eq!(store.deferred.len(), 1);
    }

    #[test]
    fn with_room_to_spare_a_coarse_first_restream_finds_the_kept_coarse_set() {
        let mut store = roomy();
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let fine_texture = FakeTexture::made(1024);

        keep(&mut store, coarse, &coarse_texture, 10);
        // The handle moves to the finer set, then lets it go.
        keep(&mut store, fine, &fine_texture, 11);

        assert_eq!(store.kept.len(), 2);
        assert_eq!(store.kept_bytes, 64 + 1024);
        assert!(store.deferred.is_empty());
        // Streamed in again coarse first: a kept hit, as on main.
        assert!(store.find(coarse, &[0; 14], 0).is_some_and(|(t, _)| t.same(&coarse_texture)));
        assert_consistent(&store);
        // The coarser set let go again with the finer one kept: kept too.
        release(&mut store, coarse, &coarse_texture, 12);
        assert_eq!(store.kept.len(), 2);
    }

    #[test]
    fn short_of_room_only_when_the_kept_side_is_at_its_ceiling_or_the_card_is_short() {
        let mut store = Store::<FakeTexture> { limit: 100, ..Store::default() };
        assert!(!store.short_of_room(100));
        assert!(store.short_of_room(101));
        store.pressure_need = 1;
        assert!(store.short_of_room(0));
        store.pressure_need = 0;
        store.limit = 0;
        assert!(store.short_of_room(0));
    }

    #[test]
    fn an_unmade_finer_set_retires_no_coarser_one() {
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let fine_texture = FakeTexture::unmade();

        // Finer entered after the coarser one was kept.
        let mut store = Store::<FakeTexture>::default();
        keep(&mut store, coarse, &coarse_texture, 10);
        enter(&mut store, fine, &fine_texture, 11);
        assert!(store.by_name.contains_key(&coarse));
        release(&mut store, fine, &fine_texture, 12);
        assert!(!store.by_name.contains_key(&fine));
        assert!(store.find(coarse, &[0; 14], 0).is_some());

        // Coarser let go while the unmade finer one is shown.
        let mut store = Store::<FakeTexture>::default();
        enter(&mut store, fine, &fine_texture, 20);
        keep(&mut store, coarse, &coarse_texture, 21);
        assert_eq!(store.kept_bytes, 64);
        release(&mut store, fine, &fine_texture, 22);
        assert!(store.find(coarse, &[0; 14], 0).is_some());
    }

    #[test]
    fn pending_finer_does_not_replace_kept_coarser_until_copy_completes() {
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let fine_texture = FakeTexture::pending();
        assert!(!fine_texture.unmade());
        assert_eq!(fine_texture.bytes(), None);
        let mut store = roomy();
        keep(&mut store, coarse, &coarse_texture, 10);
        store.pressure_need = 1;
        enter(&mut store, fine, &fine_texture, 11);
        assert!(store.by_name.contains_key(&coarse));
        assert_eq!(store.kept_bytes, 64);
        assert!(store.deferred.is_empty());
        // Pending store reuse is still allowed; only replacement requires copy completion.
        let (found, _) = store.find(fine, &[0; 14], 0).expect("pending reuse");
        assert!(found.same(&fine_texture));
        release(&mut store, fine, &found, 12);
        fine_texture.allocate(128);
        // Precreated but not copied: neither opportunistic replacement nor
        // releasing a coarser texture may discard the last completed set.
        store.drop_coarser_kept(fine, 13);
        assert!(store.by_name.contains_key(&coarse));
        assert_eq!(store.kept_bytes, 64);
        assert!(store.deferred.is_empty());
        assert!(!store.has_usable_finer(coarse, &[0; 14]));
        fine_texture.complete_copy();
        assert!(store.has_usable_finer(coarse, &[0; 14]));
        release(&mut store, fine, &fine_texture, 14);
        assert!(!store.by_name.contains_key(&coarse));
        assert_eq!(store.kept_bytes, 128);
        assert_eq!(store.deferred.len(), 1);
        assert!(store.deferred[0].same(&coarse_texture));
    }

    #[test]
    fn releasing_coarser_while_finer_is_pending_or_failed_is_not_replacement() {
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let pending = FakeTexture::pending();
        let mut store = roomy();
        store.pressure_need = 1;
        enter(&mut store, fine, &pending, 20);
        keep(&mut store, coarse, &coarse_texture, 21);
        assert_eq!(store.kept_bytes, 64);
        assert!(store.deferred.is_empty());
        pending.0.bytes.set(None).expect("pending allocation failed");
        assert!(pending.unmade());
        release(&mut store, fine, &pending, 22);
        assert!(!store.by_name.contains_key(&fine));
        assert!(store.find(coarse, &[0; 14], 0).is_some_and(|(t, _)| t.same(&coarse_texture)));
        assert_consistent(&store);
    }

    #[test]
    fn releasing_coarser_while_finer_is_allocated_but_incomplete_keeps_it() {
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let incomplete = FakeTexture::pending();
        incomplete.allocate(128);
        let mut store = roomy();
        store.pressure_need = 1;
        enter(&mut store, fine, &incomplete, 20);
        keep(&mut store, coarse, &coarse_texture, 21);
        store.drop_coarser_kept(fine, 21);
        assert!(store.by_name.contains_key(&coarse));
        assert_eq!(store.kept_bytes, 64);
        assert!(store.deferred.is_empty());
        incomplete.complete_copy();
        store.drop_coarser_kept(fine, 22);
        assert!(!store.by_name.contains_key(&coarse));
        assert_eq!(store.kept_bytes, 0);
        assert_eq!(store.deferred.len(), 1);
        assert_consistent(&store);
    }

    #[test]
    fn pending_finer_does_not_override_ordinary_kept_ceiling() {
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let pending = FakeTexture::pending();
        let mut store = Store::<FakeTexture>::default();
        enter(&mut store, fine, &pending, 30);
        enter(&mut store, coarse, &coarse_texture, 31);
        store.release_at(coarse, &coarse_texture, 32, |store| {
            store.trim_to_limit(|store, why| store.drop_oldest(32, why));
        });
        assert!(!store.by_name.contains_key(&coarse));
        assert_eq!(store.kept_bytes, 0);
        assert!(store.by_name.contains_key(&fine));
        assert_eq!(store.deferred.len(), 1);
        assert!(store.deferred[0].same(&coarse_texture));
        assert_consistent(&store);
    }

    #[test]
    fn a_finer_set_of_another_description_retires_no_coarser_one() {
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let fine_texture = FakeTexture::made(1024);

        // Finer entered (and kept) after the coarser one was kept.
        let mut store = Store::<FakeTexture>::default();
        keep(&mut store, coarse, &coarse_texture, 10);
        enter_with_key(&mut store, fine, [1; 14], &fine_texture, 11);
        assert!(store.by_name.contains_key(&coarse));
        release(&mut store, fine, &fine_texture, 12);
        assert_eq!(store.kept.len(), 2);

        // Coarser let go while the finer one of another description is shown.
        let mut store = Store::<FakeTexture>::default();
        enter_with_key(&mut store, fine, [1; 14], &fine_texture, 20);
        keep(&mut store, coarse, &coarse_texture, 21);
        assert_eq!(store.kept_bytes, 64);
        assert!(store.find(coarse, &[0; 14], 0).is_some());
    }

    #[test]
    fn a_kept_set_shown_again_and_let_go_is_kept_again_beside_its_siblings() {
        let coarse = name(3, 7, 6);
        let fine = name(3, 7, 2);
        let coarse_texture = FakeTexture::made(64);
        let fine_texture = FakeTexture::made(1024);

        let mut store = roomy();
        keep(&mut store, coarse, &coarse_texture, 10);
        keep(&mut store, fine, &fine_texture, 11);
        let (found, _) = store.find(fine, &[0; 14], 0).expect("kept");
        assert_consistent(&store);
        assert_eq!(store.kept.len(), 1);
        release(&mut store, fine, &found, 12);
        assert_eq!(store.kept.len(), 2);
        assert_eq!(store.by_content.0.get(&(3, 7)).map(|levels| levels.len()), Some(2));

        // Short of room: kept again, and the coarser sibling makes way.
        let mut store = roomy();
        keep(&mut store, coarse, &coarse_texture, 20);
        keep(&mut store, fine, &fine_texture, 21);
        let (found, _) = store.find(fine, &[0; 14], 0).expect("kept");
        store.limit = 0;
        release(&mut store, fine, &found, 22);
        assert!(!store.by_name.contains_key(&coarse));
        assert_eq!(store.by_content.0.get(&(3, 7)).unwrap().as_slice(), &[2]);
    }

    /// A seeded mix of enters, releases, finds and drops (the oldest, as a
    /// trim does, and any kept one, as `compact` does through `drop_kept`)
    /// over a few sources and first levels, made and unmade, two
    /// descriptions, with and without room: the index stays exact.
    #[test]
    fn random_operations_keep_the_index_in_step_with_the_store() {
        use crate::cardmem::KeptDrop;
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for limit in [0, 4096, u64::MAX] {
            let mut store = Store::<FakeTexture> { limit, ..Store::default() };
            let mut shown: Vec<(Name, FakeTexture)> = Vec::new();
            for frame in 0..3000u64 {
                let n = name(next(3) as u32, 0, next(5) as u32);
                let key = [next(2) as u32; 14];
                match next(6) {
                    0 | 1 => {
                        let texture = if next(6) == 0 {
                            FakeTexture::unmade()
                        } else {
                            FakeTexture::made(1 + next(512) as u64)
                        };
                        if store.enter_at(n, key, &texture, None, frame) {
                            shown.push((n, texture));
                        }
                    }
                    2 if !shown.is_empty() => {
                        let (n, texture) = shown.swap_remove(next(shown.len()));
                        store.release_at(n, &texture, frame, |_| {});
                    }
                    3 => {
                        if let Some((texture, _)) = store.find(n, &key, 0) {
                            shown.push((n, texture));
                        }
                    }
                    4 => {
                        store.drop_oldest(frame, KeptDrop::Target);
                    }
                    _ if !store.kept.is_empty() => {
                        let since = *store.kept.keys().nth(next(store.kept.len())).unwrap();
                        assert!(store.drop_kept(frame, since, KeptDrop::Target).is_some());
                    }
                    _ => {}
                }
                assert_consistent(&store);
                store.deferred.clear();
                store.going.clear();
            }
        }
    }

    fn seed_store(unrelated: u32, variants: u32) -> Store<FakeTexture> {
        let mut store = Store::<FakeTexture>::default();
        let mut since = 0u64;
        for path in 1000..(1000 + unrelated) {
            since += 1;
            let texture_name = name(path, 0, 0);
            store.insert_entry(
                texture_name,
                Stored { hosted: FakeTexture::made(1), key: [0; 14], users: 0, since, bytes: 1, seen: 0, hashes: None },
            );
            store.kept.insert(since, texture_name);
            store.kept_bytes += 1;
        }
        for first in 1..=variants {
            since += 1;
            let texture_name = name(1, 0, first);
            store.insert_entry(
                texture_name,
                Stored { hosted: FakeTexture::made(1), key: [0; 14], users: 0, since, bytes: 1, seen: 0, hashes: None },
            );
            store.kept.insert(since, texture_name);
            store.kept_bytes += 1;
        }
        store
    }

    // Equivalent linear lookup baseline: scan every stored texture, collect
    // matching coarser variants, then retire them and update the source index.
    // Test-only: main has no coarser-variant retirement, so the benchmark
    // below compares two implementations of this PR's policy, not this PR
    // with main.
    fn drop_coarser_scan(store: &mut Store<FakeTexture>, name: Name, frame: u64) {
        let candidates: Vec<_> = store
            .by_name
            .iter()
            .filter_map(|(&candidate, stored)| {
                (candidate.path == name.path
                    && candidate.index == name.index
                    && candidate.first > name.first
                    && stored.users == 0)
                    .then_some(candidate)
            })
            .collect();
        for candidate in candidates {
            if let Some(removed) = store.by_name.remove(&candidate) {
                store.kept.remove(&removed.since);
                store.kept_bytes = store.kept_bytes.saturating_sub(removed.bytes);
                if !removed.hosted.leaving() {
                    super::push_going(&mut store.going, crate::host::started(), frame, removed.bytes);
                }
                store.deferred.push(removed.hosted);
                add(SUPERSEDED, 1);
            }
        }
        store.by_content.0.remove(&(name.path, name.index));
    }

    /// Microbenchmark only; run with `cargo test --release --locked -p larp-gpu --lib mips::store_content_tests::indexed_drop_scales_with_variant_count_not_total_store_size -- --ignored --nocapture`.
    #[test]
    #[ignore = "microbenchmark; not a timing-sensitive CI test"]
    fn indexed_drop_scales_with_variant_count_not_total_store_size() {
        use std::time::{Duration, Instant};

        fn median(samples: &mut [Duration]) -> Duration {
            samples.sort_unstable();
            samples[samples.len() / 2]
        }

        const UNRELATED: u32 = 10_000;
        const VARIANTS: u32 = 16;
        const RUNS: usize = 7;
        let target = name(1, 0, 0);
        let mut scan_samples = Vec::with_capacity(RUNS);
        let mut indexed_samples = Vec::with_capacity(RUNS);

        for _ in 0..RUNS {
            let mut store = seed_store(UNRELATED, VARIANTS);
            let start = Instant::now();
            drop_coarser_scan(&mut store, target, 100);
            scan_samples.push(start.elapsed());
            assert_eq!(store.kept_bytes, u64::from(UNRELATED));
            assert_eq!(store.by_name.len(), UNRELATED as usize);
            assert_eq!(store.deferred.len(), VARIANTS as usize);
            assert_eq!(store.going.iter().map(|g| g.2).sum::<u64>(), u64::from(VARIANTS));
            assert!(!store.by_content.0.contains_key(&(1, 0)));

            let mut store = seed_store(UNRELATED, VARIANTS);
            let start = Instant::now();
            store.drop_coarser_kept(target, 100);
            indexed_samples.push(start.elapsed());
            assert_eq!(store.kept_bytes, u64::from(UNRELATED));
            assert_eq!(store.by_name.len(), UNRELATED as usize);
            assert_eq!(store.deferred.len(), VARIANTS as usize);
            assert_eq!(store.going.iter().map(|g| g.2).sum::<u64>(), u64::from(VARIANTS));
            assert!(!store.by_content.0.contains_key(&(1, 0)));
        }

        let scan = median(&mut scan_samples);
        let indexed = median(&mut indexed_samples);
        eprintln!(
            "coarser mip drop: linear scan {scan:?}, indexed in-place {indexed:?}, speedup {:.2}x ({UNRELATED} unrelated entries, {VARIANTS} variants, {RUNS} runs)",
            scan.as_secs_f64() / indexed.as_secs_f64(),
        );
    }

}

#[cfg(test)]
mod bare_object_tests {
    use super::*;

    const DESC: [u32; 14] = [0; 14];

    /// A loaded handle with no texture: its description is of no texture.
    fn handle_without_texture() -> u64 {
        let handle = hand_out_loaded(&Loaded { texture: 0, desc: DESC, memory: 0, size: 0, row_prefix_len: 0 });
        assert!(is_loaded(handle));
        field_names(handle, true);
        handle
    }

    #[test]
    fn an_object_without_a_texture_names_the_handle_until_it_goes() {
        let handle = handle_without_texture();
        assert!(matches!(object_asked(handle, &DESC, 0), AtHandle::Bare));
        // Another description than the handle's.
        let mut other = DESC;
        other[4] = 64;
        assert!(matches!(object_asked(handle, &other, 0), AtHandle::Bare));
        field_names(handle, false);
        object_gone(handle);
        assert!(is_loaded(handle), "the second object still names it");
        object_gone(handle);
        assert!(!is_loaded(handle), "released with its last object");
    }
}

#[cfg(test)]
mod going_credit_tests {
    use super::{credit_going, expire_going, push_going, GOING_FRAMES};
    use std::{collections::{BTreeMap, VecDeque}, hint::black_box, time::Instant};

    type Credits = VecDeque<(u64, u64, u64)>;

    fn total_by_expiry(q: &Credits) -> BTreeMap<(u64, u64), u64> {
        let mut totals: BTreeMap<_, u64> = BTreeMap::new();
        for &(submitted, at, bytes) in q {
            let value = totals.entry((submitted, at)).or_default();
            *value = value.saturating_add(bytes);
        }
        totals
    }

    fn assert_same(old: &Credits, new: &Credits) {
        assert_eq!(old.is_empty(), new.is_empty());
        assert_eq!(total_by_expiry(old), total_by_expiry(new));
        for asked in [0, 1, 8192, 1 << 30, u64::MAX] {
            assert_eq!(old.iter().fold(asked, |left, g| left.saturating_sub(g.2)), credit_going(new, asked));
        }
    }

    #[test]
    fn going_coalesces_only_equal_adjacent_expiry_keys_and_saturates_credit() {
        let mut old = Credits::new();
        let mut new = Credits::new();
        for (started, frame, bytes) in [
            (5,10,1),(5,10,8),(6,10,2),(5,11,4),(5,10,7),
            (5,10,u64::MAX),(5,10,32),(7,12,0),
        ] {
            old.push_back((started,frame,bytes));
            push_going(&mut new,started,frame,bytes);
            assert_same(&old,&new);
        }
        assert_eq!(new.iter().copied().collect::<Vec<_>>(), [(5,10,9),(6,10,2),(5,11,4),(5,10,u64::MAX),(7,12,0)]);
        // Equal frame with different submission IDs, and equal submission
        // with different frame IDs, must expire independently.
        for (finished,frame) in [(5,12),(5,13),(6,13),(6,14),(7,15)] {
            old.retain(|&(started,at,_)| finished < started || frame < at + GOING_FRAMES);
            expire_going(&mut new,finished,frame);
            assert_same(&old,&new);
        }
        assert!(new.is_empty());
    }

    #[test]
    fn going_credits_match_per_drop_oracle_with_out_of_order_keys() {
        let mut state = 0x7d2a84ecb497a6f1u64;
        let mut next = || { state ^= state<<13;state ^= state>>7;state ^= state<<17;state };
        for _ in 0..256 {
            let (mut old,mut new) = (Credits::new(),Credits::new());
            for _ in 0..256 {
                let started = next()%24;
                let frame = next()%32; // non-monotone, including reused frame keys
                let bytes = if next()%31==0 {u64::MAX} else {next()%8192};
                for _ in 0..1+next()%8 {
                    old.push_back((started,frame,bytes));
                    push_going(&mut new,started,frame,bytes);
                }
                if next()%4==0 {
                    let finished=next()%24;
                    let current=next()%32;
                    old.retain(|&(s,f,_)| finished<s || current<f+GOING_FRAMES);
                    expire_going(&mut new,finished,current);
                }
                assert_same(&old,&new);
            }
        }
    }

    #[test]
    #[ignore = "component benchmark; run optimized on a quiet machine"]
    fn going_credit_batch_component_bench() {
        // Timing includes pushes, expiry and deficit scans, with exactly
        // the same drop records. Dense and delayed retirement are synthetic;
        // the profiler's all-drop count cannot prove this fallback prevalence.
        fn run(batch: usize, delayed: bool, grouped: bool) -> (u64,usize,usize) {
            let mut queue=Credits::new();
            let (mut checksum,mut peak)=(0u64,0usize);
            for frame in 1..=512u64 {
                let finished=if delayed {0} else {frame.saturating_sub(1)};
                for i in 0..batch {
                    let started=frame;
                    let bytes=4096 + (i as u64 % 8)*4096;
                    if grouped {push_going(&mut queue,started,frame,bytes)}
                    else {queue.push_back((started,frame,bytes))}
                }
                if grouped {expire_going(&mut queue,finished,frame)}
                else {queue.retain(|&(s,f,_)|finished<s || frame<f+GOING_FRAMES)}
                let asked=black_box(1u64<<40);
                let left=if grouped {credit_going(&queue,asked)}
                         else {queue.iter().fold(asked,|left,g|left.saturating_sub(g.2))};
                checksum=checksum.wrapping_add(left);
                peak=peak.max(queue.len());
            }
            black_box((checksum,peak,queue.capacity()))
        }
        for (label,batch,delayed) in [
            ("sparse",1,false),("sparse-delayed",1,true),("burst",16,false),("burst-delayed",16,true),
            ("dense",64,false),("dense-delayed",64,true),
        ] {
            let (mut old,mut new)=(Vec::new(),Vec::new());
            let (mut counts_before,mut counts_after)=((0,0),(0,0));
            for pair in 0..9 {
                let mut witness = None;
                for grouped in [pair%2!=0,pair%2==0] {
                    let start=Instant::now();
                    let (checksum,len,cap)=run(black_box(batch),black_box(delayed),grouped);
                    let ns=start.elapsed().as_nanos();
                    if let Some(expected)=witness {assert_eq!(checksum,expected)} else {witness=Some(checksum)}
                    if grouped {new.push(ns);counts_after=(len,cap)} else {old.push(ns);counts_before=(len,cap)}
                }
            }
            old.sort_unstable();new.sort_unstable();
            println!("{label}: old {:.3} [{:.3}..{:.3}] ms grouped {:.3} [{:.3}..{:.3}] ms peak records/cap {:?}->{:?}",
                     old[4] as f64/1e6,old[0] as f64/1e6,old[8] as f64/1e6,
                     new[4] as f64/1e6,new[0] as f64/1e6,new[8] as f64/1e6,counts_before,counts_after);
        }
    }
}
