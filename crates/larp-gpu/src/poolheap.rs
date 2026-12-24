//! The title's alias pool on the host: its resources' host copies share
//! memory where the title has them share physical pages.
//!
//! The title's render targets, the other textures its passes write and its
//! pass-lifetime buffers lie in one reservation, the alias pool, whose
//! address pages show few physical pages: resources whose passes do not
//! overlap are given the same pages.
//! A drive as a Series S had 1,739 MiB of addresses over 360 MiB of pages.
//! A host copy of memory of its own for each resource holds what the
//! addresses come to, not what the pages do: 1,072 MiB for the 530
//! resources used in one run, 1,645 for all 644.
//!
//! Here the pool's resources are placed in one heap, and two of them
//! overlap in it only if the title has them share a physical page. That
//! restriction is what makes the title's own records enough: the title
//! takes a resource into use by a barrier from the undefined layout, with
//! the discard flag or a clear behind it for a texture, and at that barrier
//! puts every resource that shares a page with it back to undefined
//! (`crate::barriers` passes them unchanged), which is what D3D12 asks of
//! resources that share memory. Two resources the title does not have
//! share get no such barriers between them, however far apart their passes
//! are, so they never overlap here. The title's pages cannot be followed
//! page by page: it gives a resource pages that are not next to each
//! other, and a placed resource is one range of its heap. So the layer
//! packs them itself under the restriction, which came to 387 MiB for
//! those 530 resources and 476 for the 644.
//!
//! **The members** are the title's objects at addresses in the pool
//! ([`member`], at `crate::resource` `create_at_address`; [`gone`] at their
//! end). The title places the pool and creates every object of it before
//! any is used, at start-up and again at a frame reset, where it frees the
//! reservation and takes a new one.
//!
//! **The layout** of a reservation is made at the first host copy asked
//! for in it ([`texture`], [`buffer`]): each member's size and alignment
//! from the device, the physical pages under it from `larp_hle`
//! (`crate::regions::pool_pages`), the members packed largest first at the
//! lowest offset where everything they would overlap shares a page with
//! them, and a heap of what that comes to. A host whose heaps hold one kind
//! of resource gets a heap for targets, one for other textures and one for
//! buffers. A member made after the layout, or whose description is not
//! the one laid out, gets memory of its own as before (counted).
//!
//! A placed resource holds its heap (private data), so the heap of a layout
//! the title has replaced goes with the last resource in it. The title
//! normally releases its members before it places the pool again, but a view slot
//! keeps what it shows until something looks at the slot, and the title need
//! not write it again: so a replaced layout is kept here ([`Replaced`]) while
//! a submission has the slots that still show a resource in its heaps made
//! again from their records (`crate::host` `let_replaced_pools_go`), and
//! until nothing is placed in them. A recorded list can keep a host copy
//! long after the title released every member, so residency is given back
//! before the heap goes ([`Evicted`]), once no submission sent from then on
//! should read it. A layout no title object outlived is evicted at its
//! replacement: the look due at once makes its slots again before the next
//! submission is sent. One a title object outlived is evicted only after a
//! look begun after the release of the last of them, as a look keeps the
//! slot of an object that lives, and after the submission that look was
//! made for ([`Eviction`]). A list recorded before that release and not sent
//! yet can still name a resource in the heap, whose host copy is alive but
//! would not be resident: the eviction waits for the lists live then
//! (`crate::host::retire_after_lists`).
//!
//! The heap is cut into heaps of at most [`heap_most`] bytes where no member
//! lies across the cut ([`in_parts`]).
//!
//! Sharing is for a card that has no room for a host copy each
//! (`crate::cardmem::share_pool`). Where that hangs on what the members
//! come to (`crate::cardmem::share_pool_of`), it is decided for a whole
//! placement at the first host copy asked for in it, so no member of it is
//! made one way and the next another; with room, nothing else here is used.
//!
//! D3D12 asks a texture placed in a heap to be cleared, discarded or copied
//! into whole before anything else uses it, where it is a target or a depth
//! texture; a committed one comes ready. The title, whose console asks
//! nothing of the sort, takes some into use for the first time with no
//! discard. So each is discarded once here, ahead of the first submission
//! sent after it was made ([`first_use`], [`take_first_uses`]).
//!
//! The memory of a texture taken into use holds what the member before it
//! left: `crate::barriers` gives it zeros where the title's shaders may read
//! it unwritten.
//!
//! Lock order: [`STATE`] is taken under a texture's own lock
//! (`crate::resource` `hosted`); a buffer's copy asks for its place with no
//! lock of `crate::shadow`'s held. Under it only the reservations' lock
//! (`crate::regions`) and the card's figures' (`crate::cardmem`) are taken,
//! and `larp_hle`'s table of pages is asked without waiting for it. A place
//! is fixed per member and nothing is reserved by asking: a copy made and
//! let go unused (another thread's was stored first) leaves nothing behind.
//! A submission takes it for its look at the replaced layouts with only its
//! own lock held, and never while it looks at or makes slots. [`FIRST_USES`]
//! is taken under a texture's own lock too, and nothing is taken under it.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_NONE,
    D3D12_HEAP_FLAGS, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET, D3D12_RESOURCE_HEAP_TIER_2, ID3D12Heap,
    ID3D12Pageable, ID3D12Resource,
};

const PAGE: usize = 64 << 10;

/// A title object at an address of the pool.
struct Member {
    /// The object (several may be made at one address; the last is the
    /// member).
    object: usize,
    /// The end of its title memory.
    end: usize,
    /// Its host copy's description (a buffer's: its bytes on 64 KiB), and
    /// the formats a texture's host copy is made castable to
    /// (`crate::formatviews::casts_for`).
    desc: D3D12_RESOURCE_DESC,
    casts: Box<[u32]>,
}

/// Where a member's host copy lies.
struct Place {
    heap: usize,
    offset: u64,
    desc: D3D12_RESOURCE_DESC,
}

/// A reservation's layout.
struct Layout {
    range: (usize, usize),
    /// Which placement of the pool it is of
    /// (`crate::regions::pool_placements`).
    placement: u64,
    heaps: Vec<ID3D12Heap>,
    places: HashMap<usize, Place>,
}

/// Share the layout's one COM reference with retirement so that [`left`]
/// does not count the retirement itself as a placed resource.
type Heaps = Arc<[ID3D12Heap]>;

/// A layout the title replaced: it placed the pool again, or freed the
/// reservation. Nothing is placed in its heaps any more.
struct Replaced {
    placement: u64,
    /// Held here so that a resource placed in one is known by it
    /// ([`heap_of`]): no other heap has its address meanwhile.
    heaps: Heaps,
    /// The view slots that let go of a resource in them, the looks made
    /// for such slots, and when the next is due (`crate::host::now_ms`;
    /// `u64::MAX`: none).
    slots: usize,
    looks: u64,
    due: u64,
    eviction: Eviction,
}

/// When a replaced layout's heaps are handed to retirement for eviction
/// ([`Evicted`]). A view slot goes on showing a resource of the layout
/// until a look makes the slot again (`crate::host`
/// `let_replaced_pools_go`), and a look keeps the slot of a title object
/// that lives: so the heaps of a layout a title object outlived go only
/// after a look begun after the release of the last of them.
enum Eviction {
    /// Handed to retirement.
    Handed,
    /// These title objects of the layout live ([`State::objects`]' keys).
    Owners(HashSet<usize>),
    /// The last of them was released: the next look begun hands the heaps
    /// to retirement when it ends.
    Released,
    /// A look began after the last release: it hands the heaps to
    /// retirement when it ends.
    Looking,
}

/// A replaced layout's end here ([`State::ended`], [`State::looked`]).
struct Ended {
    layout: Replaced,
    /// How many resources are still placed in its heaps.
    left: usize,
}

/// What a look at the slots of replaced layouts ends with
/// ([`State::looked`]).
struct Looked {
    /// The layouts let go of.
    ended: Vec<Ended>,
    /// The heaps to hand to retirement for eviction.
    evict: Vec<Heaps>,
}

/// The looks made for the slots of a replaced layout, the second this long
/// after the first and each later one that much longer after the one before:
/// the last is 45 seconds after the first. While a title object of the
/// layout lives, none is made after the last; its release brings one more.
const LOOKS: u64 = 10;
const LOOK_AGAIN_MS: u64 = 1000;

#[derive(Default)]
struct State {
    /// By address.
    members: BTreeMap<usize, Member>,
    /// Unlike `members`, retain every object at an address until its own
    /// release, with the placement in which it was registered.
    objects: HashMap<usize, (usize, u64)>,
    layouts: Vec<Layout>,
    replaced: Vec<Replaced>,
    /// Reservations (with their placement) whose members each have memory
    /// of their own: no heap could be made, or the card has room. Not tried
    /// again.
    refused: Vec<(usize, usize, u64)>,
}
// SAFETY: D3D12 objects are free-threaded.
unsafe impl Send for State {}

impl State {
    /// The layouts of placements before `placement`, and of reservations
    /// not in `live`, are replaced. Return the heaps of those no title
    /// object outlived, ready for retirement: the look due at once makes
    /// their slots again before the next submission is sent.
    fn replace(&mut self, placement: u64, live: &[(usize, usize)]) -> Vec<Heaps> {
        let mut due = Vec::new();
        for l in self.layouts.extract_if(.., |l| l.placement < placement || !live.contains(&l.range)) {
            let owners: HashSet<_> = self
                .objects
                .iter()
                .filter_map(|(&object, &(address, since))| {
                    (since <= l.placement && l.places.contains_key(&address)).then_some(object)
                })
                .collect();
            let heaps: Heaps = l.heaps.into();
            let eviction = if owners.is_empty() {
                due.push(heaps.clone());
                Eviction::Handed
            } else {
                Eviction::Owners(owners)
            };
            self.replaced.push(Replaced { placement: l.placement, heaps, slots: 0, looks: 0, due: 0, eviction });
        }
        due
    }

    /// `object` at `address` ended. A layout it was the last live title
    /// object of is due a look at once; its heaps go after that look
    /// ([`Eviction::Released`]), not here. Whether a look became due.
    fn gone(&mut self, object: usize, address: usize) -> bool {
        if self.members.get(&address).is_some_and(|m| m.object == object) {
            self.members.remove(&address);
        }
        if self.objects.remove(&object).is_none() {
            return false;
        }
        let mut due = false;
        for r in &mut self.replaced {
            if let Eviction::Owners(owners) = &mut r.eviction
                && owners.remove(&object)
                && owners.is_empty()
            {
                r.eviction = Eviction::Released;
                r.due = 0;
                due = true;
            }
        }
        due
    }

    /// Takes the replaced layouts with nothing placed in their heaps
    /// (`left`: how many resources are). A member need not have made a host
    /// copy: one that lives does not keep empty heaps.
    fn ended(&mut self, left: impl Fn(&Replaced) -> usize) -> Vec<Ended> {
        self.replaced.extract_if(.., |r| left(r) == 0).map(|layout| Ended { layout, left: 0 }).collect()
    }

    /// A look at the slots of the replaced layouts due at time `now` begins:
    /// their heaps, by address. It follows every release already made
    /// ([`Eviction::Looking`]).
    fn due(&mut self, now: u64) -> Vec<usize> {
        let mut heaps = Vec::new();
        for r in self.replaced.iter_mut().filter(|r| r.due <= now) {
            if matches!(r.eviction, Eviction::Released) {
                r.eviction = Eviction::Looking;
            }
            heaps.extend(r.heaps.iter().map(raw));
        }
        heaps
    }

    /// The slots of replaced layouts were looked for at time `now`, and
    /// `slots` of them let go of resources in a layout's heaps (`None`: that
    /// layout was not looked for). Hands the heaps of the layouts whose look
    /// began after their last title object's release to retirement; takes
    /// the layouts with nothing placed in their heaps now, and those looked
    /// for [`LOOKS`] times that no title object of theirs keeps.
    fn looked(
        &mut self,
        now: u64,
        slots: impl Fn(&Replaced) -> Option<usize>,
        left: impl Fn(&Replaced) -> usize,
    ) -> Looked {
        let mut evict = Vec::new();
        for r in &mut self.replaced {
            let Some(slots) = slots(r) else { continue };
            r.slots += slots;
            r.looks += 1;
            r.due = now + LOOK_AGAIN_MS * r.looks;
            match r.eviction {
                Eviction::Looking => {
                    evict.push(r.heaps.clone());
                    r.eviction = Eviction::Handed;
                }
                // Released while this look went on, which began before it
                // and kept its slots: the next is due at once.
                Eviction::Released => r.due = 0,
                // Looked at again only once the last of them is released.
                Eviction::Owners(_) if r.looks >= LOOKS => r.due = u64::MAX,
                Eviction::Owners(_) | Eviction::Handed => {}
            }
        }
        let mut ended = self.ended(&left);
        ended.extend(
            self.replaced
                .extract_if(.., |r| r.looks >= LOOKS && matches!(r.eviction, Eviction::Handed))
                .map(|layout| Ended { left: left(&layout), layout }),
        );
        Looked { ended, evict }
    }

    /// The heaps, by address, that a barrier recorded for a submission
    /// already counted as started may still touch: those not handed to
    /// retirement for eviction. One handed over later waits for that
    /// submission.
    fn resident(&self) -> HashSet<usize> {
        let replaced = self.replaced.iter().filter(|r| !matches!(r.eviction, Eviction::Handed));
        self.layouts.iter().flat_map(|l| l.heaps.iter()).chain(replaced.flat_map(|r| r.heaps.iter())).map(raw).collect()
    }

    /// Tells [`replaced_due`] what there is to look at.
    fn publish(&self) {
        OLDEST.store(self.layouts.iter().map(|l| l.placement).min().unwrap_or(u64::MAX), Relaxed);
        DUE.store(self.replaced.iter().map(|r| r.due).min().unwrap_or(u64::MAX), Relaxed);
    }
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// The earliest placement a layout stands for, and when the next look for
/// the slots of a replaced one is due (`u64::MAX`: none): what
/// [`replaced_due`] goes by without the lock.
static OLDEST: AtomicU64 = AtomicU64::new(u64::MAX);
static DUE: AtomicU64 = AtomicU64::new(u64::MAX);

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

// Since the start.
const LAID_OUT: usize = 0;
const PLACED_TEXTURES: usize = 1;
const PLACED_BUFFERS: usize = 2;
/// A host copy asked for at a pool address that the layout does not have
/// (made after it), and one whose description is not the one laid out.
const LATE: usize = 3;
const UNLIKE: usize = 4;
/// The pages could not be asked without waiting; a heap was refused; a
/// placement was refused (the caller then makes the copy on its own).
const BUSY: usize = 5;
const NO_HEAP: usize = 6;
const REFUSED: usize = 7;
const EVICTED: usize = 8;
const NOT_EVICTED: usize = 9;
const COUNTS: usize = 10;
static COUNT: [AtomicU64; COUNTS] = [const { AtomicU64::new(0) }; COUNTS];
/// Of the layout made last: members, the bytes of a host copy each, the
/// heaps' bytes.
static LAST: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// The title made `object`, of host description `desc`, at `[address,
/// end)` (a buffer's: its bytes on 64 KiB): a member, if the address is in
/// the pool.
/// `casts`: the formats a texture's host copy is made castable to.
pub(crate) fn member(object: usize, address: usize, end: usize, desc: D3D12_RESOURCE_DESC, casts: Box<[u32]>) {
    if crate::regions::pool_range_of(address).is_none() {
        return;
    }
    let mut g = state();
    let s = g.get_or_insert_with(State::default);
    s.objects.insert(object, (address, crate::regions::pool_placements()));
    s.members.insert(address, Member { object, end, desc, casts });
}

#[cfg(test)]
thread_local! {
    /// Run with [`gone`]'s arguments as it is entered, before anything can
    /// return early: tests of when a release reaches the pool.
    pub(crate) static ON_GONE: std::cell::RefCell<Option<Box<dyn FnMut(usize, usize)>>> =
        const { std::cell::RefCell::new(None) };
}

/// `object` at `address` ended. The heaps of a layout it outlived go after
/// the next look at the slots ([`replaced_due`]), not here: a slot may
/// still show it.
pub(crate) fn gone(object: usize, address: usize) {
    #[cfg(test)]
    ON_GONE.with_borrow_mut(|probe| {
        if let Some(probe) = probe {
            probe(object, address);
        }
    });
    let mut g = state();
    let Some(s) = g.as_mut() else { return };
    if s.gone(object, address) {
        s.publish();
    }
}

/// Where the host copy of the texture at `address`, of host description
/// `desc`, is placed: the heap and the offset. `None`: it is made with
/// memory of its own.
pub(crate) fn texture(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, u64)> {
    let found = place(address, desc);
    if found.is_some() {
        COUNT[PLACED_TEXTURES].fetch_add(1, Relaxed);
    }
    found
}

/// As [`texture`], for the host copy of the buffer at `address` of `size`
/// bytes (on 64 KiB).
pub(crate) fn buffer(address: usize, size: u64) -> Option<(ID3D12Heap, u64)> {
    let found = place(address, &buffer_desc(size));
    if found.is_some() {
        COUNT[PLACED_BUFFERS].fetch_add(1, Relaxed);
    }
    found
}

/// The textures placed in a pool's heap and not used yet, with the host
/// layout each was made in.
static FIRST_USES: Mutex<Vec<(ID3D12Resource, u32)>> = Mutex::new(Vec::new());

/// `LARP_ALIAS_INIT`, off unless asked for: the pool gives textures that share a title page one
/// place, so the discard of one can meet what another still holds.
pub(crate) fn first_uses_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| first_uses_enabled(std::env::var_os("LARP_ALIAS_INIT").as_deref()))
}

fn first_uses_enabled(value: Option<&std::ffi::OsStr>) -> bool {
    // Unlike switch::on, a mistyped value must not enable an experiment
    // that can overwrite another resource's contents.
    larp_core::switch::asked_in("LARP_ALIAS_INIT", value).unwrap_or(false)
}

/// `texture` was just placed in a pool's heap in host layout `layout`: it is
/// discarded once, ahead of the next submission. Called before anything can
/// name the texture, so no submission that does goes ahead of that.
pub(crate) fn first_use(texture: &ID3D12Resource, layout: u32) {
    if first_uses_on() {
        FIRST_USES.lock().unwrap_or_else(|e| e.into_inner()).push((texture.clone(), layout));
    }
}

/// What [`first_use`] was told of since the last call ([`take_first_uses`]).
#[derive(Default)]
pub(crate) struct FirstUses {
    /// To discard, each with the layout it is left in.
    pub(crate) discard: Vec<(ID3D12Resource, u32)>,
    /// Not to touch: the caller only lets go of them, as of the others, once
    /// its submission has finished.
    pub(crate) left: Vec<ID3D12Resource>,
}

/// Both registration and taking use the same immutable switch; with it
/// off the queue has never been populated. Do not take its mutex on every
/// submission merely to find it empty.
fn take_queued_first_uses<T>(enabled: bool, queue: &Mutex<Vec<T>>) -> Vec<T> {
    if !enabled {
        return Vec::new();
    }
    std::mem::take(&mut *queue.lock().unwrap_or_else(|e| e.into_inner()))
}
/// The textures to discard ahead of a submission counted as started, under
/// the submission lock.
pub(crate) fn take_first_uses() -> FirstUses {
    let queued = take_queued_first_uses(first_uses_on(), &FIRST_USES);
    if queued.is_empty() {
        return FirstUses::default();
    }
    let resident = state().as_ref().map(State::resident).unwrap_or_default();
    let (mut discard, mut left) = (Vec::with_capacity(queued.len()), Vec::new());
    for (texture, layout) in queued {
        if to_discard(crate::host::references(&texture), heap_of(&texture), &resident) {
            discard.push((texture, layout));
        } else {
            left.push(texture);
        }
    }
    FirstUses { discard, left }
}

/// Whether a queued texture with `references` to it, the queue's included,
/// placed in `heap`, is discarded. Not one nobody else holds: no list can use
/// it any more, and its memory is other members'. Nor one whose heap may be
/// evicted by the time the card gets there.
fn to_discard(references: u32, heap: Option<usize>, resident: &HashSet<usize>) -> bool {
    references > 1 && heap.is_some_and(|heap| resident.contains(&heap))
}

/// A placement the host refused: the caller made the copy on its own.
pub(crate) fn refused() {
    COUNT[REFUSED].fetch_add(1, Relaxed);
}

/// The private data under which a placed resource holds its heap ([`hold`]).
// {8E0B2F64-6C1D-4E57-9A33-51D0C7A4E2B9}
const KEY: windows::core::GUID = windows::core::GUID::from_u128(0x8e0b2f64_6c1d_4e57_9a33_51d0c7a4e2b9);
const HEAP_PTR_SIZE: u32 = size_of::<*mut std::ffi::c_void>() as u32;

/// Whether host resource `resource` was placed in a pool's heap ([`hold`]):
/// its memory is other members' too, so what it held before the title took
/// it into use again is not what it was left with.
pub(crate) fn pooled(resource: &ID3D12Resource) -> bool {
    pooled_with(
        |size, data| {
            // SAFETY: a plain query on a live object; `data` is either `None`
            // for a size-only probe or points to a `HEAP_PTR_SIZE`-byte slot
            // matching `*size`.
            unsafe { resource.GetPrivateData(&KEY, size, data) }
        },
        |raw| {
            // SAFETY: `heap_of_with` only invokes `release` when `GetPrivateData`
            // succeeded with `size == HEAP_PTR_SIZE` and a non-null interface
            // pointer from `hold`, so the host added a reference that ends here.
            drop(unsafe { <ID3D12Heap as windows::core::Interface>::from_raw(raw) });
        },
    )
}

/// The address of the heap `resource` was made to hold ([`hold`]), if any:
/// to compare with heaps held meanwhile ([`replaced_due`]).
pub(crate) fn heap_of(resource: &ID3D12Resource) -> Option<usize> {
    heap_of_with(
        |size, data| {
            // SAFETY: a plain query on a live object, into a place of the size
            // given for the one pointer `hold` keeps there.
            unsafe { resource.GetPrivateData(&KEY, size, data) }
        },
        |raw| {
            // SAFETY: `heap_of_with` only invokes `release` when `GetPrivateData`
            // succeeded with `size == HEAP_PTR_SIZE` and a non-null interface
            // pointer from `hold`, so the host added a reference that ends here.
            drop(unsafe { <ID3D12Heap as windows::core::Interface>::from_raw(raw) });
        },
    )
}

fn pooled_with(
    mut query: impl FnMut(&mut u32, Option<*mut std::ffi::c_void>) -> windows::core::Result<()>,
    release: impl FnOnce(*mut std::ffi::c_void),
) -> bool {
    let mut size = 0u32;
    let asked = query(&mut size, None);
    match size_probe(&asked, size) {
        SizeProbe::Found => true,
        SizeProbe::Missing => false,
        SizeProbe::RetryBuffered => heap_of_with(query, release).is_some(),
    }
}

fn heap_of_with(
    mut query: impl FnMut(&mut u32, Option<*mut std::ffi::c_void>) -> windows::core::Result<()>,
    release: impl FnOnce(*mut std::ffi::c_void),
) -> Option<usize> {
    let mut raw: *mut std::ffi::c_void = std::ptr::null_mut();
    let mut size = HEAP_PTR_SIZE;
    query(&mut size, Some((&raw mut raw).cast())).ok()?;
    if size != HEAP_PTR_SIZE || raw.is_null() {
        return None;
    }
    release(raw);
    Some(raw as usize)
}

/// The heaps, by address, of the layouts the title has replaced whose slots
/// are to be looked for at time `now` ([`Replaced`]); `None`, at the cost of
/// three loads, while there are none. They stay until [`replaced_looked`]:
/// both are called under the submission lock alone.
pub(crate) fn replaced_due(now: u64) -> Option<Vec<usize>> {
    // A placement of the pool is seen here before anything is placed in it:
    // the old heaps can go before the new ones are made.
    let placement = crate::regions::pool_placements();
    if OLDEST.load(Relaxed) >= placement && DUE.load(Relaxed) > now {
        return None;
    }
    let (due, ended, heaps) = {
        let mut g = state();
        let s = g.as_mut()?;
        let due = s.replace(placement, &crate::regions::pool_ranges());
        let ended = s.ended(left);
        let heaps = s.due(now);
        s.publish();
        (due, ended, heaps)
    };
    retire(due);
    ended.into_iter().for_each(Ended::say);
    (!heaps.is_empty()).then_some(heaps)
}

/// The slots that showed resources in `heaps` ([`replaced_due`]'s at `now`)
/// were looked for, and as many as `slots` has for each let go of them. A
/// layout a title object outlived has its heaps handed to retirement here,
/// by the first look begun after the release of the last of them, so after
/// the submission this look is made for. A layout's heaps are let go here
/// with the last resource in them, or after [`LOOKS`] looks: what is placed
/// in them then holds them, as before.
pub(crate) fn replaced_looked(now: u64, heaps: &[usize], slots: &[usize]) {
    let of = |r: &Replaced| {
        let theirs = |heap: usize| r.heaps.iter().any(|own| raw(own) == heap);
        heaps.iter().zip(slots).filter(|&(&heap, _)| theirs(heap)).map(|(_, &n)| n).reduce(|a, b| a + b)
    };
    let Looked { ended, evict } = {
        let mut g = state();
        let Some(s) = g.as_mut() else { return };
        let looked = s.looked(now, of, left);
        s.publish();
        looked
    };
    retire(evict);
    ended.into_iter().for_each(Ended::say);
}

fn raw(heap: &ID3D12Heap) -> usize {
    windows::core::Interface::as_raw(heap) as usize
}

fn retire(due: Vec<Heaps>) {
    for heaps in due {
        crate::host::retire_after_lists(Evicted(heaps), |heaps| {
            #[cfg(test)]
            HANDED.fetch_add(1, Relaxed);
            crate::host::retire(heaps);
        });
    }
}

/// Layouts' heaps handed to retirement for eviction, counted as they are
/// handed (the driver call comes later, on the worker).
#[cfg(test)]
static HANDED: AtomicU64 = AtomicU64::new(0);

/// Since the start: the layouts whose heaps were handed to retirement for
/// eviction, and those the driver evicted.
#[cfg(test)]
pub(crate) fn evictions() -> (u64, u64) {
    (HANDED.load(Relaxed), COUNT[EVICTED].load(Relaxed))
}

/// Dropped after the last submission that could use these heaps. An idle
/// retire can drop inline under a texture lock, and synchronous completion
/// under the submission lock. Only the worker makes the driver call.
struct Evicted(Heaps);

impl Drop for Evicted {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        static WORKER: OnceLock<Option<Arc<crate::work_queue::WorkQueue<Heaps>>>> = OnceLock::new();
        let worker = WORKER.get_or_init(|| {
            crate::work_queue::spawn_pool("larp-pool-evict", 1, None, 0, || {}, |heaps: Heaps| {
                let Some(host) = crate::host::host_if_initialized() else { return };
                if evict(&heaps, |heaps| {
                    let pageables: Vec<_> = heaps.iter().cloned().map(|h| Some(ID3D12Pageable::from(h))).collect();
                    // SAFETY: the host created these heaps, held through the
                    // call, so the call itself is sound. GPU work that reads
                    // a resource in them after this is not, and of that only
                    // part is ruled out (module docs): the layout was
                    // replaced; no title object of it lives, or none did at
                    // the replacement; a look begun after that ran over the
                    // slots that showed a resource in them and made them
                    // again from their records, before the next submission
                    // was sent; and host::retire waited out the submissions
                    // running or being prepared then, after the lists live
                    // when the heaps were handed over had ended
                    // (host::retire_after_lists). A slot that look left
                    // unchanged can still name such a resource.
                    unsafe { host.device.Evict(&pageables) }
                }) {
                    COUNT[EVICTED].fetch_add(1, Relaxed);
                }
            })
        });
        if !worker.as_ref().is_some_and(|q| q.push(self.0.clone())) {
            COUNT[NOT_EVICTED].fetch_add(1, Relaxed);
        }
    }
}

fn evict<T>(heaps: &[T], driver: impl FnOnce(&[T]) -> windows::core::Result<()>) -> bool {
    if heaps.is_empty() {
        return false;
    }
    if let Err(e) = driver(heaps) {
        COUNT[NOT_EVICTED].fetch_add(1, Relaxed);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(error = %e, "alias pool: Evict failed, leaving the heaps to their last resource (said once)"));
        return false;
    }
    true
}

/// How many resources are placed in the heaps of `layout`: each holds its
/// heap once ([`hold`]), beside the reference the layout has. (A heap
/// [`place`] gave for a resource not made yet counts as one too.)
fn left(layout: &Replaced) -> usize {
    layout.heaps.iter().map(|heap| crate::host::references(heap).saturating_sub(1) as usize).sum()
}

impl Ended {
    /// Lets the layout's heaps go and says so: the line that tells whether
    /// view slots were what kept them.
    fn say(self) {
        let Replaced { placement, heaps, slots, looks, .. } = self.layout;
        // SAFETY: plain queries of live heaps.
        let bytes: u64 = heaps.iter().map(|heap| unsafe { heap.GetDesc() }.SizeInBytes).sum();
        drop(heaps);
        tracing::info!(
            "alias pool: the title replaced its placement {placement}, {} MB shared: {slots} view slots let go of what they \
             showed there in {looks} look(s), {} resources are still placed in it: {}",
            bytes >> 20,
            self.left,
            if self.left == 0 { "no resources left" } else { "still held, not looked at again" },
        );
    }
}

/// Outcome of a null-buffer `GetPrivateData` size query in [`pooled`]:
/// runtimes may answer with `S_OK` or `DXGI_ERROR_MORE_DATA` and the pointer
/// size; runtimes that reject a null `pData` with `E_INVALIDARG` or return
/// `DXGI_ERROR_MORE_DATA` without writing a size are retried with a buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SizeProbe {
    /// Entry exists with a pointer-sized payload (`S_OK` or `DXGI_ERROR_MORE_DATA`).
    Found,
    /// No pooled heap entry (`DXGI_ERROR_NOT_FOUND`, zero/mismatched size, or other error).
    Missing,
    /// The runtime rejected the null-buffer probe (`E_INVALIDARG`) or reported
    /// `DXGI_ERROR_MORE_DATA` without writing the required size; confirm with a
    /// pointer-sized buffer via [`heap_of_with`].
    RetryBuffered,
}

fn size_probe(asked: &windows::core::Result<()>, size: u32) -> SizeProbe {
    use windows::Win32::Foundation::E_INVALIDARG;
    use windows::Win32::Graphics::Dxgi::DXGI_ERROR_MORE_DATA;
    match asked {
        Ok(()) if size == HEAP_PTR_SIZE => SizeProbe::Found,
        Ok(()) => SizeProbe::Missing,
        Err(e) if e.code() == DXGI_ERROR_MORE_DATA => {
            if size == HEAP_PTR_SIZE {
                SizeProbe::Found
            } else if size == 0 {
                SizeProbe::RetryBuffered
            } else {
                SizeProbe::Missing
            }
        }
        Err(e) if e.code() == E_INVALIDARG => SizeProbe::RetryBuffered,
        Err(_) => SizeProbe::Missing,
    }
}

#[cfg(test)]
mod held_tests {
    use super::{HEAP_PTR_SIZE, heap_of_with, pooled_with};
    use std::ffi::c_void;
    use windows::Win32::Foundation::E_INVALIDARG;
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_MORE_DATA, DXGI_ERROR_NOT_FOUND};

    fn held(asked: &windows::core::Result<()>, size: u32) -> bool {
        matches!(super::size_probe(asked, size), super::SizeProbe::Found)
    }

    /// A size query that found data says so by either answer, with a size; none
    /// found (DXGI_ERROR_NOT_FOUND, or no size) is not held.
    #[test]
    fn found_by_either_answer_with_a_size() {
        assert!(held(&Ok(()), 8));
        assert!(held(&Err(DXGI_ERROR_MORE_DATA.into()), 8));
        assert!(!held(&Ok(()), 0));
        assert!(!held(&Err(DXGI_ERROR_MORE_DATA.into()), 0));
        assert!(!held(&Err(DXGI_ERROR_NOT_FOUND.into()), 0));
        assert!(!held(&Err(DXGI_ERROR_NOT_FOUND.into()), 8));
        assert!(!held(&Err(E_INVALIDARG.into()), 0));
        assert!(!held(&Ok(()), 4));
        assert!(!held(&Err(DXGI_ERROR_MORE_DATA.into()), 16));
    }

    #[test]
    fn pooled_falls_back_to_buffered_query_on_e_invalidarg() {
        let fake_ptr = std::ptr::without_provenance_mut::<c_void>(0x1234_5678);

        // Pooled case: null-buffer probe rejected with E_INVALIDARG, buffered retry succeeds.
        let mut calls = 0usize;
        let mut released = Vec::new();
        let is_pooled = pooled_with(
            |size, data| {
                calls += 1;
                match data {
                    None => Err(E_INVALIDARG.into()),
                    Some(ptr) => {
                        assert!(*size >= HEAP_PTR_SIZE);
                        *size = HEAP_PTR_SIZE;
                        // SAFETY: caller provides a slot of at least `HEAP_PTR_SIZE` bytes matching `*size`.
                        unsafe { ptr.cast::<*mut c_void>().write(fake_ptr) };
                        Ok(())
                    }
                }
            },
            |raw| released.push(raw),
        );
        assert!(is_pooled);
        assert_eq!(calls, 2);
        assert_eq!(released, vec![fake_ptr]);

        // Unpooled case: null-buffer probe rejected with E_INVALIDARG, buffered retry returns NOT_FOUND.
        let mut calls = 0usize;
        let mut released = Vec::new();
        let is_pooled = pooled_with(
            |size, data| {
                calls += 1;
                match data {
                    None => Err(E_INVALIDARG.into()),
                    Some(_) => {
                        *size = 0;
                        Err(DXGI_ERROR_NOT_FOUND.into())
                    }
                }
            },
            |raw| released.push(raw),
        );
        assert!(!is_pooled);
        assert_eq!(calls, 2);
        assert!(released.is_empty());

        // Always-invalid case: E_INVALIDARG on both null and buffered calls.
        let mut calls = 0usize;
        let mut released = Vec::new();
        let is_pooled = pooled_with(
            |_size, _data| {
                calls += 1;
                Err(E_INVALIDARG.into())
            },
            |raw| released.push(raw),
        );
        assert!(!is_pooled);
        assert_eq!(calls, 2);
        assert!(released.is_empty());
    }

    #[test]
    fn pooled_falls_back_when_more_data_omits_required_size() {
        let fake_ptr = std::ptr::without_provenance_mut::<c_void>(0x8765_4321);

        // Pooled case: null-buffer probe returns DXGI_ERROR_MORE_DATA without writing *size.
        let mut calls = 0usize;
        let mut released = Vec::new();
        let is_pooled = pooled_with(
            |size, data| {
                calls += 1;
                match data {
                    None => {
                        *size = 0;
                        Err(DXGI_ERROR_MORE_DATA.into())
                    }
                    Some(ptr) => {
                        assert!(*size >= HEAP_PTR_SIZE);
                        *size = HEAP_PTR_SIZE;
                        // SAFETY: caller provides a slot of at least `HEAP_PTR_SIZE` bytes matching `*size`.
                        unsafe { ptr.cast::<*mut c_void>().write(fake_ptr) };
                        Ok(())
                    }
                }
            },
            |raw| released.push(raw),
        );
        assert!(is_pooled);
        assert_eq!(calls, 2);
        assert_eq!(released, vec![fake_ptr]);

        // Negative control: null-buffer probe returns DXGI_ERROR_MORE_DATA with size 0, retry returns NOT_FOUND.
        let mut calls = 0usize;
        let mut released = Vec::new();
        let is_pooled = pooled_with(
            |size, data| {
                calls += 1;
                match data {
                    None => {
                        *size = 0;
                        Err(DXGI_ERROR_MORE_DATA.into())
                    }
                    Some(_) => Err(DXGI_ERROR_NOT_FOUND.into()),
                }
            },
            |raw| released.push(raw),
        );
        assert!(!is_pooled);
        assert_eq!(calls, 2);
        assert!(released.is_empty());
    }

    #[test]
    fn pooled_skips_buffered_retry_on_direct_answers() {
        for (res, out_size, expected) in [
            (Ok(()), HEAP_PTR_SIZE, true),
            (Err(DXGI_ERROR_MORE_DATA.into()), HEAP_PTR_SIZE, true),
            (Err(DXGI_ERROR_NOT_FOUND.into()), 0, false),
            (Ok(()), 0, false),
            (Ok(()), HEAP_PTR_SIZE / 2, false),
            (Err(DXGI_ERROR_MORE_DATA.into()), HEAP_PTR_SIZE * 2, false),
        ] {
            let mut calls = 0usize;
            let mut released = Vec::new();
            let got = pooled_with(
                |size, data| {
                    calls += 1;
                    assert!(data.is_none(), "unexpected buffered retry");
                    *size = out_size;
                    res.clone()
                },
                |raw| released.push(raw),
            );
            assert_eq!(got, expected);
            assert_eq!(calls, 1);
            assert!(released.is_empty());
        }
    }

    #[test]
    fn heap_of_rejects_mismatched_and_zero_sizes_without_releasing() {
        let valid_ptr = std::ptr::without_provenance_mut::<c_void>(0x0000_0010_0000_1000);
        let sentinel_ptr = std::ptr::without_provenance_mut::<c_void>(0xDEAD_BEEF_CAFE_BABE);

        // Positive control: Ok(()) with exact HEAP_PTR_SIZE and non-null pointer.
        let mut released = Vec::new();
        let got = heap_of_with(
            |size, data| {
                assert_eq!(*size, HEAP_PTR_SIZE);
                let ptr = data.expect("buffered query expected");
                *size = HEAP_PTR_SIZE;
                // SAFETY: caller provides a `HEAP_PTR_SIZE`-byte slot.
                unsafe { ptr.cast::<*mut c_void>().write(valid_ptr) };
                Ok(())
            },
            |raw| released.push(raw),
        );
        assert_eq!(got, Some(valid_ptr as usize));
        assert_eq!(released, vec![valid_ptr]);

        // Truncated Ok(()): writes 4 bytes making raw non-null, reports size = HEAP_PTR_SIZE / 2.
        let mut released = Vec::new();
        let got = heap_of_with(
            |size, data| {
                let ptr = data.expect("buffered query expected");
                assert!(*size >= HEAP_PTR_SIZE / 2);
                *size = HEAP_PTR_SIZE / 2;
                // SAFETY: caller provides a `HEAP_PTR_SIZE`-byte slot; writing 4 bytes fits.
                unsafe { ptr.cast::<u32>().write(0x1234_5678) };
                Ok(())
            },
            |raw| released.push(raw),
        );
        assert_eq!(got, None);
        assert!(released.is_empty());

        // Zero-byte Ok(()): leaves non-null sentinel written while reporting size = 0.
        let mut released = Vec::new();
        let got = heap_of_with(
            |size, data| {
                let ptr = data.expect("buffered query expected");
                *size = 0;
                // SAFETY: caller provides a `HEAP_PTR_SIZE`-byte slot.
                unsafe { ptr.cast::<*mut c_void>().write(sentinel_ptr) };
                Ok(())
            },
            |raw| released.push(raw),
        );
        assert_eq!(got, None);
        assert!(released.is_empty());

        // Oversized Ok(()): reports size = HEAP_PTR_SIZE * 2 with non-null sentinel.
        let mut released = Vec::new();
        let got = heap_of_with(
            |size, data| {
                let ptr = data.expect("buffered query expected");
                *size = HEAP_PTR_SIZE * 2;
                // SAFETY: caller provides a `HEAP_PTR_SIZE`-byte slot.
                unsafe { ptr.cast::<*mut c_void>().write(sentinel_ptr) };
                Ok(())
            },
            |raw| released.push(raw),
        );
        assert_eq!(got, None);
        assert!(released.is_empty());

        // Null pointer with Ok(()) and exact size.
        let mut released = Vec::new();
        let got = heap_of_with(
            |size, data| {
                let _ = data.expect("buffered query expected");
                *size = HEAP_PTR_SIZE;
                Ok(())
            },
            |raw| released.push(raw),
        );
        assert_eq!(got, None);
        assert!(released.is_empty());

        // Error results (DXGI_ERROR_MORE_DATA, E_INVALIDARG, DXGI_ERROR_NOT_FOUND), even if buffer dirtied.
        for (err, out_size) in [
            (DXGI_ERROR_MORE_DATA, HEAP_PTR_SIZE * 2),
            (E_INVALIDARG, 0),
            (DXGI_ERROR_NOT_FOUND, 0),
        ] {
            let mut released = Vec::new();
            let got = heap_of_with(
                |size, data| {
                    let ptr = data.expect("buffered query expected");
                    *size = out_size;
                    // SAFETY: caller provides a `HEAP_PTR_SIZE`-byte slot.
                    unsafe { ptr.cast::<*mut c_void>().write(sentinel_ptr) };
                    Err(err.into())
                },
                |raw| released.push(raw),
            );
            assert_eq!(got, None);
            assert!(released.is_empty());
        }
    }
}

#[cfg(test)]
mod first_use_tests {
    use super::{first_uses_enabled, take_queued_first_uses, to_discard};
    use std::ffi::OsStr;
    use std::sync::Mutex;
    use std::collections::HashSet;

    #[test]
    fn alias_init_requires_a_recognized_on_word() {
        for value in [None, Some(""), Some("0"), Some("off"), Some("typo")] {
            assert!(!first_uses_enabled(value.map(OsStr::new)), "{value:?}");
        }
        for value in ["1", "on", "true", "yes"] {
            assert!(first_uses_enabled(Some(OsStr::new(value))), "{value:?}");
        }
    }

    #[test]
    fn disabled_first_uses_do_not_lock_or_drain_the_queue() {
        let queue = Mutex::new(vec![42]);
        let guard = queue.lock().unwrap();
        let (sent, received) = std::sync::mpsc::channel();
        let result = std::thread::scope(|scope| {
            let queue = &queue;
            let reader = scope.spawn(move || sent.send(take_queued_first_uses(false, queue)).unwrap());
            // The producer cannot release the queue until the disabled call
            // has returned. A timeout is a failure, not a timing target.
            let result = received.recv_timeout(std::time::Duration::from_secs(5));
            drop(guard);
            reader.join().unwrap();
            result
        });
        assert_eq!(result.unwrap(), Vec::<i32>::new());
        assert_eq!(take_queued_first_uses(true, &queue), [42]);
        assert!(take_queued_first_uses(true, &queue).is_empty());
    }
    #[test]
    fn only_a_texture_in_use_in_a_resident_heap_is_discarded() {
        let resident = HashSet::from([0x1000, 0x2000]);
        assert!(to_discard(2, Some(0x1000), &resident));
        assert!(to_discard(3, Some(0x2000), &resident));
        assert!(!to_discard(1, Some(0x1000), &resident), "nobody holds it but the queue");
        assert!(!to_discard(2, Some(0x3000), &resident), "its heap was handed over for eviction");
        assert!(!to_discard(2, None, &resident), "in no heap of the pool");
    }
}

#[cfg(test)]
mod replaced_tests {
    use super::*;

    const POOL: (usize, usize) = (0x1000_0000, 0x2000_0000);
    const ELSEWHERE: (usize, usize) = (0x5000_0000, 0x6000_0000);

    /// A state with a layout per (range, placement); no heaps.
    fn laid_out(layouts: &[((usize, usize), u64)]) -> State {
        let layout = |&(range, placement): &_| Layout { range, placement, heaps: Vec::new(), places: HashMap::new() };
        State { layouts: layouts.iter().map(layout).collect(), ..Default::default() }
    }

    fn placements(s: &State) -> (Vec<u64>, Vec<u64>) {
        (s.layouts.iter().map(|l| l.placement).collect(), s.replaced.iter().map(|r| r.placement).collect())
    }

    fn with_owner() -> State {
        let mut s = laid_out(&[(POOL, 1)]);
        s.layouts[0].places.insert(POOL.0, Place { heap: 0, offset: 0, desc: buffer_desc(1) });
        s.objects.insert(10, (POOL.0, 1));
        s
    }

    /// Whether layout `r` waits for the look that follows its last title
    /// object's release, due at once.
    fn released(r: &Replaced) -> bool {
        matches!(r.eviction, Eviction::Released) && r.due == 0
    }

    /// A submission's look at the slots begins at `now`: the placements of
    /// the replaced layouts it looks at.
    fn begin(s: &mut State, now: u64) -> Vec<u64> {
        let placements = s.replaced.iter().filter(|r| r.due <= now).map(|r| r.placement).collect();
        s.due(now);
        placements
    }

    /// The look `begun` ends at `now`, no slot having let go and `left`
    /// resources still placed in each layout: the layouts let go, and the
    /// heaps handed to retirement for eviction.
    fn end(s: &mut State, now: u64, begun: &[u64], left: usize) -> (Vec<Ended>, Vec<Heaps>) {
        let Looked { ended, evict } = s.looked(now, |r| begun.contains(&r.placement).then_some(0), |_| left);
        (ended, evict)
    }

    /// A list recorded and not submitted yet may name a resource in the old
    /// heaps; the submissions running do not tell of it.
    #[test]
    fn replaced_heaps_are_not_evicted_before_a_list_recorded_by_then_has_run() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "replaced_heaps_are_not_evicted_before_a_list_recorded_by_then_has_run",
            &[],
            || {
                let mut list = crate::descriptor::stage::Live::default();
                list.begin();
                super::retire(vec![Heaps::from([])]);
                assert_eq!(evictions().0, 0, "a recorded list is live");
                list.end();
                assert_eq!(evictions().0, 1);
                super::retire(vec![Heaps::from([])]);
                assert_eq!(evictions().0, 2, "no list is live: at once, as before");
            },
        );
    }

    /// While a title object of a replaced layout lives, its slot may show it:
    /// looks keep the heaps. Its release evicts nothing by itself; the next
    /// look, due at once, lets go of what slots still showed and only then
    /// hands the heaps to retirement, once.
    #[test]
    fn the_last_release_evicts_only_after_the_next_look() {
        let mut s = with_owner();
        assert!(s.replace(2, &[POOL]).is_empty(), "an owner lives: nothing is evicted at the replacement");
        let heaps = s.replaced[0].heaps.clone();
        let begun = begin(&mut s, 0);
        assert_eq!(begun, [1]);
        assert!(end(&mut s, 0, &begun, 1).1.is_empty(), "the owner lives");

        assert!(s.gone(10, POOL.0), "the last release makes a look due");
        assert!(released(&s.replaced[0]), "the release hands nothing over: the next look does");
        // Well before the next look the owner alone would have had.
        let now = 1;
        let begun = begin(&mut s, now);
        assert_eq!(begun, [1], "a look is due at once after the last release");
        let (ended, evicted) = end(&mut s, now, &begun, 1);
        assert!(ended.is_empty(), "a resource is still placed in it");
        assert_eq!(evicted.len(), 1);
        assert!(Arc::ptr_eq(&evicted[0], &heaps));

        let now = s.replaced[0].due;
        let begun = begin(&mut s, now);
        assert_eq!(begun, [1]);
        assert!(end(&mut s, now, &begun, 1).1.is_empty(), "evicted once");
    }

    /// A look that began while the owner lived kept its slots: a release
    /// before it ends waits for the next look.
    #[test]
    fn a_release_during_a_look_evicts_after_the_next_one() {
        let mut s = with_owner();
        assert!(s.replace(2, &[POOL]).is_empty());
        let heaps = s.replaced[0].heaps.clone();
        let begun = begin(&mut s, 0);
        assert_eq!(begun, [1]);
        assert!(s.gone(10, POOL.0), "the last release makes a look due");
        assert!(end(&mut s, 0, &begun, 1).1.is_empty(), "the look began while the owner lived");
        assert!(released(&s.replaced[0]), "still waiting for a look begun after the release");

        let begun = begin(&mut s, 0);
        assert_eq!(begun, [1], "a look is still due at once");
        let evicted = end(&mut s, 0, &begun, 1).1;
        assert_eq!(evicted.len(), 1);
        assert!(Arc::ptr_eq(&evicted[0], &heaps));
    }

    /// A layout no title object outlived is handed to retirement at its
    /// replacement, and no look hands it again.
    #[test]
    fn a_layout_without_owners_is_evicted_once_at_its_replacement() {
        let mut s = laid_out(&[(POOL, 1)]);
        let due = s.replace(2, &[POOL]);
        assert_eq!(due.len(), 1);
        assert!(Arc::ptr_eq(&due[0], &s.replaced[0].heaps));
        let mut now = 0;
        for _ in 0..LOOKS {
            let begun = begin(&mut s, now);
            assert_eq!(begun, [1]);
            assert!(end(&mut s, now, &begun, 1).1.is_empty());
            now = s.replaced.first().map_or(now, |r| r.due);
        }
        assert!(s.replaced.is_empty(), "let go after its last look");
    }

    #[test]
    fn only_freed_and_older_layouts_are_scheduled_once() {
        let mut s = laid_out(&[(POOL, 1), (ELSEWHERE, 2), (POOL, 2), (POOL, 3)]);
        let due = s.replace(2, &[POOL]);
        assert_eq!(placements(&s), (vec![2, 3], vec![1, 2]));
        assert_eq!(due.len(), 2);
        assert!(Arc::ptr_eq(&due[0], &s.replaced[0].heaps));
        assert!(Arc::ptr_eq(&due[1], &s.replaced[1].heaps));
        assert!(s.replace(2, &[POOL]).is_empty());
    }

    #[test]
    fn a_live_object_keeps_its_old_heap_resident_across_address_reuse() {
        let mut s = with_owner();
        s.layouts.extend(laid_out(&[(POOL, 2)]).layouts);
        s.objects.insert(11, (POOL.0, 1));
        s.objects.insert(12, (POOL.0, 2));
        assert!(s.replace(2, &[POOL]).is_empty());
        assert!(!s.gone(10, POOL.0), "object 11 of the old placement lives: no look is due");
        let begun = begin(&mut s, 0);
        assert!(end(&mut s, 0, &begun, 1).1.is_empty(), "object 11 of the old placement lives");
        assert!(s.gone(11, POOL.0), "the last of the old placement's objects makes a look due");
        let begun = begin(&mut s, 0);
        let due = end(&mut s, 0, &begun, 1).1;
        assert_eq!(due.len(), 1);
        assert!(Arc::ptr_eq(&due[0], &s.replaced[0].heaps));
        // Object 12 is of the new placement.
        assert!(!s.gone(12, POOL.0));
        assert_eq!(placements(&s), (vec![2], vec![1]));
    }

    #[test]
    fn a_member_without_a_host_copy_does_not_pin_unused_heaps() {
        let mut s = with_owner();
        assert!(s.replace(2, &[POOL]).is_empty());
        assert!(matches!(&s.replaced[0].eviction, Eviction::Owners(owners) if owners.contains(&10)));
        assert_eq!(s.ended(|_| 0).len(), 1);
        assert!(s.replaced.is_empty());
        assert!(!s.gone(10, POOL.0), "no look is due for a layout let go of");
    }

    /// After the last of its looks, a layout whose title object still lives
    /// is no longer looked at, but kept: the release brings one more look,
    /// and the heaps are evicted after it.
    #[test]
    fn a_release_after_the_last_look_evicts_after_one_more() {
        let mut s = with_owner();
        assert!(s.replace(2, &[POOL]).is_empty());
        let heaps = s.replaced[0].heaps.clone();
        let mut now = 0;
        for _ in 0..LOOKS {
            now = s.replaced[0].due;
            let begun = begin(&mut s, now);
            assert!(end(&mut s, now, &begun, 1).1.is_empty(), "the owner lives");
        }
        assert!(begin(&mut s, u64::MAX - 1).is_empty(), "no look after the last, however late");

        assert!(s.gone(10, POOL.0), "the release makes a look due again");
        assert!(released(&s.replaced[0]));
        let now = now + 1;
        let begun = begin(&mut s, now);
        assert_eq!(begun, [1], "the release brings a look");
        let (ended, evicted) = end(&mut s, now, &begun, 1);
        assert_eq!(evicted.len(), 1);
        assert!(Arc::ptr_eq(&evicted[0], &heaps));
        assert_eq!(ended.iter().map(|e| (e.layout.placement, e.layout.looks)).collect::<Vec<_>>(), [(1, LOOKS + 1)]);
        assert!(s.replaced.is_empty());
    }

    #[test]
    fn eviction_skips_empty_batches_and_tolerates_driver_failure() {
        use windows::Win32::Foundation::E_NOTIMPL;
        let mut calls = Vec::new();
        let mut driver = |heaps: &[u32]| {
            calls.push(heaps.to_vec());
            if heaps == [1, 2] { Err(E_NOTIMPL.into()) } else { Ok(()) }
        };
        assert!(!evict(&[], &mut driver));
        assert!(!evict(&[1, 2], &mut driver));
        assert!(evict(&[3], &mut driver));
        assert_eq!(calls, [vec![1, 2], vec![3]]);
    }

    /// The same range placed again replaces the layout it had; a thread
    /// that comes late with the placement before does not replace the new one.
    #[test]
    fn a_placement_of_the_same_range_replaces_the_layout_before_it() {
        let mut s = laid_out(&[(POOL, 1)]);
        s.replace(1, &[POOL]);
        assert_eq!(placements(&s), (vec![1], vec![]));
        s.replace(2, &[POOL]);
        assert_eq!(placements(&s), (vec![], vec![1]));

        let mut s = laid_out(&[(POOL, 2)]);
        s.replace(1, &[POOL]);
        assert_eq!(placements(&s), (vec![2], vec![]));
        // A reservation the title freed.
        s.replace(2, &[ELSEWHERE]);
        assert_eq!(placements(&s), (vec![], vec![2]));
    }

    /// A replaced layout stays until nothing is placed in its heaps,
    /// whatever becomes of another.
    #[test]
    fn a_replaced_layout_stays_until_nothing_is_placed_in_it() {
        let mut s = laid_out(&[(POOL, 1), (POOL, 2)]);
        s.replace(3, &[POOL]);
        let held = |r: &Replaced| if r.placement == 1 { 3 } else { 0 };
        let ended = s.ended(held);
        assert_eq!(ended.iter().map(|e| (e.layout.placement, e.left)).collect::<Vec<_>>(), [(2, 0)]);
        assert_eq!(placements(&s).1, [1]);

        // Its slots let go of two resources; the third is still there.
        assert!(s.looked(500, |_| Some(2), |_| 1).ended.is_empty());
        assert_eq!((s.replaced[0].slots, s.replaced[0].looks, s.replaced[0].due), (2, 1, 500 + LOOK_AGAIN_MS));
        let ended = s.looked(1500, |_| Some(1), |_| 0).ended;
        assert_eq!(ended.iter().map(|e| (e.left, e.layout.slots, e.layout.looks)).collect::<Vec<_>>(), [(0, 3, 2)]);
        assert_eq!(placements(&s).1, []);
    }

    /// What goes on holding a heap is looked for a number of times, ever
    /// further apart, and the layout is then let go with it; a look for
    /// another layout's slots does not count.
    #[test]
    fn looks_for_a_layout_still_in_use_end() {
        let mut s = laid_out(&[(POOL, 1), (POOL, 2)]);
        s.replace(3, &[POOL]);
        let of_first = |r: &Replaced| (r.placement == 1).then_some(0);
        let mut now = 0;
        for look in 1..LOOKS {
            assert!(s.looked(now, of_first, |_| 1).ended.is_empty(), "look {look}");
            assert_eq!(s.replaced[0].due, now + look * LOOK_AGAIN_MS);
            now = s.replaced[0].due;
        }
        assert_eq!(now, 45_000);
        let ended = s.looked(now, of_first, |_| 1).ended;
        assert_eq!(ended.iter().map(|e| (e.layout.placement, e.layout.looks, e.left)).collect::<Vec<_>>(), [(1, LOOKS, 1)]);
        assert_eq!(placements(&s).1, [2]);
        assert_eq!((s.replaced[0].looks, s.replaced[0].due), (0, 0));
    }
}

/// `resource`, placed in `heap`, holds it until the host destroys it.
/// `false` where it cannot be made to (said once): the caller lets the
/// resource go and makes the copy on its own.
pub(crate) fn hold(resource: &ID3D12Resource, heap: &ID3D12Heap) -> bool {
    // SAFETY: a plain call on a live object; the host takes a reference of
    // its own to the heap and releases it when it destroys the resource.
    match unsafe { resource.SetPrivateDataInterface(&KEY, heap) } {
        Ok(()) => true,
        Err(e) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(error = %e, "alias pool: a resource placed in its heap could not be made to hold the heap: made on its own (said once)"));
            false
        }
    }
}

/// The description of a host buffer of `size` bytes, as
/// `Host::uav_buffer_from` makes it.
pub(crate) fn buffer_desc(size: u64) -> D3D12_RESOURCE_DESC {
    use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_TEXTURE_LAYOUT_ROW_MAJOR};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(1),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    }
}

fn same(a: &D3D12_RESOURCE_DESC, b: &D3D12_RESOURCE_DESC) -> bool {
    (a.Dimension, a.Width, a.Height, a.DepthOrArraySize, a.MipLevels, a.Format, a.SampleDesc.Count, a.SampleDesc.Quality, a.Flags)
        == (b.Dimension, b.Width, b.Height, b.DepthOrArraySize, b.MipLevels, b.Format, b.SampleDesc.Count, b.SampleDesc.Quality, b.Flags)
}

fn place(address: usize, desc: &D3D12_RESOURCE_DESC) -> Option<(ID3D12Heap, u64)> {
    let range = crate::regions::pool_range_of(address)?;
    if !crate::cardmem::share_pool()
        && !crate::cardmem::may_share_by_need()
        && !crate::cardmem::may_share_by_commit()
    {
        return None;
    }
    let placement = crate::regions::pool_placements();
    // A cold cache or a failed previous probe can enter the driver. Keep it outside STATE.
    let one_heap = crate::host::host()?
        .options()
        .is_some_and(|options| options.ResourceHeapTier.0 >= D3D12_RESOURCE_HEAP_TIER_2.0);
    let mut g = state();
    let s = g.as_mut()?;
    let mut due = Vec::new();
    let placed = place_in(s, address, desc, range, placement, one_heap, &mut due);
    drop(g);
    retire(due);
    placed
}

fn place_in(
    s: &mut State,
    address: usize,
    desc: &D3D12_RESOURCE_DESC,
    range: (usize, usize),
    placement: u64,
    one_heap: bool,
    due: &mut Vec<Heaps>,
) -> Option<(ID3D12Heap, u64)> {
    if !s.layouts.iter().any(|l| l.range == range && l.placement == placement) {
        // The layouts of placements before this one, and of reservations the
        // title freed, are replaced: a submission has their heaps let go.
        let live = crate::regions::pool_ranges();
        *due = s.replace(placement, &live);
        s.publish();
        s.refused.retain(|r| r.2 == placement && live.contains(&(r.0, r.1)));
        if s.refused.contains(&(range.0, range.1, placement)) {
            return None;
        }
        match lay_out(&s.members, range, placement, one_heap) {
            Ok(layout) => {
                s.layouts.push(layout);
                s.publish();
            }
            Err(Why::Busy) => {
                COUNT[BUSY].fetch_add(1, Relaxed);
                return None;
            }
            Err(why @ (Why::NoHeap | Why::Room)) => {
                COUNT[NO_HEAP].fetch_add(u64::from(matches!(why, Why::NoHeap)), Relaxed);
                s.refused.push((range.0, range.1, placement));
                return None;
            }
        }
    }
    let layout = s.layouts.iter().find(|l| l.range == range && l.placement == placement)?;
    let Some(place) = layout.places.get(&address) else {
        COUNT[LATE].fetch_add(1, Relaxed);
        return None;
    };
    if !same(&place.desc, desc) {
        COUNT[UNLIKE].fetch_add(1, Relaxed);
        return None;
    }
    Some((layout.heaps[place.heap].clone(), place.offset))
}

enum Why {
    Busy,
    NoHeap,
    /// The card has room for a host copy each.
    Room,
}

/// Which heap a resource of `desc` goes in on a host whose heaps hold one
/// kind: targets, other textures, buffers.
fn kind(desc: &D3D12_RESOURCE_DESC) -> usize {
    if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
        2
    } else if (desc.Flags & (D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET | D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL)).0 != 0 {
        0
    } else {
        1
    }
}

// Number of member bits stored in each row word.
const SHARE_WORD_BITS: usize = u64::BITS as usize;

/// Build the direct shared-page relation as row-major bits.
fn page_share_bits<'a>(members: usize, groups: impl Iterator<Item = &'a [usize]>) -> Vec<u64> {
    let words_per_row = members.div_ceil(SHARE_WORD_BITS);
    let mut shares = vec![0; members * words_per_row];
    // Reuse a sparse page mask; each member row touches only words used by that page.
    let mut group_mask = vec![0u64; words_per_row];
    let mut touched_words = Vec::new();
    for group in groups {
        for &member in group {
            debug_assert!(member < members);
            let word = member / SHARE_WORD_BITS;
            if group_mask[word] == 0 {
                touched_words.push(word);
            }
            group_mask[word] |= 1u64 << (member % SHARE_WORD_BITS);
        }
        for &member in group {
            let row = &mut shares[member * words_per_row..(member + 1) * words_per_row];
            for &word in &touched_words {
                row[word] |= group_mask[word];
            }
            row[member / SHARE_WORD_BITS] &= !(1u64 << (member % SHARE_WORD_BITS));
        }
        for &word in &touched_words {
            group_mask[word] = 0;
        }
        touched_words.clear();
    }
    shares
}
/// A member already placed in this heap; its range is half-open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PackedRange {
    from: u64,
    to: u64,
    member: usize,
}

/// Ranges ordered by start, retaining the members' page-sharing identities.
#[derive(Default)]
struct PackedHeap {
    ranges: Vec<PackedRange>,
}

impl PackedHeap {
    /// Places a member at the lowest aligned offset where every intersected
    /// range shares a title page with it. An incompatible intersection
    /// cannot be avoided at any greater offset below its end: the new range
    /// would still start before that end and extend past its start. Visit
    /// each incompatible range once, in start order, advancing to its
    /// aligned end rather than retrying every candidate against all ranges.
    /// The chosen offset remains zero or an aligned end of a packed range.
    /// Refuse a zero alignment or arithmetic overflow without changing the heap.
    fn place(&mut self, member: usize, size: u64, alignment: u64, share_row: &[u64]) -> Option<u64> {
        if alignment == 0 {
            return None;
        }
        let mut at = 0u64;
        let mut end = size;
        for range in &self.ranges {
            if range.from >= end {
                // All remaining starts are at or past the candidate's end.
                break;
            }
            if range.to <= at
                || share_row[range.member / SHARE_WORD_BITS] & (1u64 << (range.member % SHARE_WORD_BITS)) != 0
            {
                continue;
            }
            at = range.to.checked_next_multiple_of(alignment)?;
            end = at.checked_add(size)?;
        }
        let packed = PackedRange { from: at, to: end, member };
        if self.ranges.last().is_none_or(|range| range.from <= at) {
            // In particular, fully shared members all start at zero.
            self.ranges.push(packed);
        } else {
            let spot = self.ranges.partition_point(|range| range.from <= at);
            self.ranges.insert(spot, packed);
        }
        Some(at)
    }
}

/// The backing heap always has at least one page, rounded first to a
/// page and then to its members' largest alignment. A size that cannot
/// be represented is not a heap we can create.
fn packed_heap_size(top: u64, page: u64, alignment: u64) -> Option<u64> {
    if page == 0 || alignment == 0 {
        return None;
    }
    top.max(page).checked_next_multiple_of(page)?.checked_next_multiple_of(alignment)
}

/// A member's nonempty span within the immutable, address-ordered page
/// snapshot. Remember the first index, so a later sharing pass does not
/// have to search for it again.
#[derive(Clone, Copy)]
struct PageSpan {
    first: usize,
    end: usize,
}

fn member_page_span(pages: &[(usize, [usize; 2])], from: usize, to: usize) -> Option<PageSpan> {
    let first = pages.partition_point(|p| p.0 < from & !(PAGE - 1));
    pages.get(first).filter(|p| p.0 < to).map(|_| PageSpan { first, end: to })
}

/// Build the relation only for members with valid allocation information.
/// Their final order is the same order used for the bitset and layout.
fn page_groups(
    pages: &[(usize, [usize; 2])],
    spans: impl Iterator<Item = PageSpan>,
    mut by_page: HashMap<[usize; 2], Vec<usize>>,
) -> HashMap<[usize; 2], Vec<usize>> {
    for (member, span) in spans.enumerate() {
        for &(_, page) in pages[span.first..].iter().take_while(|p| p.0 < span.end) {
            by_page.entry(page).or_default().push(member);
        }
    }
    by_page
}

/// Bounds of what a layout by tiles would take, in pages of 64 KiB, to set beside what the
/// packed one takes: no such layout needs less than the first figure, and none has to take
/// more than the second. In such a layout each page of a host copy stands for one title page
/// of its member or for none, and the copies of one heap share the page that stands for the
/// same title page.
///
/// Which title pages a host copy smaller than its title memory stands on is open, so neither
/// figure picks some, and neither depends on the order of `groups`. In each heap:
/// - The least: the title pages of every copy that has a page for all of its own, and the most
///   any other copy needs beside those; at least the largest copy.
/// - The most: a page for each title page, or for each page of the copies that stands on one if
///   those are fewer, and beside those the pages no title page stands for, not shared.
///
/// `ones`: each member's heap and the pages its host copy takes. `groups`: the members on each
/// title page, a member's entries next to each other (one that names a page twice is on it once).
fn tile_layout_bounds<'a>(ones: &[(usize, u64)], groups: impl Iterator<Item = &'a [usize]> + Clone) -> (u64, u64) {
    fn members(group: &[usize]) -> impl Iterator<Item = usize> + '_ {
        group.chunk_by(|a, b| a == b).map(|entries| entries[0])
    }
    // The title pages under each member, and those of them the least figure has.
    let mut under = vec![0u64; ones.len()];
    for group in groups.clone() {
        members(group).for_each(|m| under[m] += 1);
    }
    let mut sure = vec![0u64; ones.len()];
    let (mut taken, mut titles) = ([0u64; 3], [0u64; 3]);
    for group in groups {
        let (mut on, mut whole) = ([false; 3], [false; 3]);
        for m in members(group) {
            let (heap, pages) = ones[m];
            on[heap] = true;
            whole[heap] |= pages >= under[m];
        }
        for heap in 0..3 {
            titles[heap] += u64::from(on[heap]);
            taken[heap] += u64::from(whole[heap]);
        }
        members(group).filter(|&m| whole[ones[m].0]).for_each(|m| sure[m] += 1);
    }
    let (mut more, mut largest, mut standing, mut beside) = ([0u64; 3], [0u64; 3], [0u64; 3], [0u64; 3]);
    for (m, &(heap, pages)) in ones.iter().enumerate() {
        let stands = pages.min(under[m]);
        more[heap] = more[heap].max(stands.saturating_sub(sure[m]));
        largest[heap] = largest[heap].max(pages);
        standing[heap] += stands;
        beside[heap] += pages - stands;
    }
    let least = (0..3).map(|h| (taken[h] + more[h]).max(largest[h])).sum();
    let most = (0..3).map(|h| titles[h].min(standing[h]) + beside[h]).sum();
    (least, most)
}

#[test]
fn a_tile_layout_takes_the_title_pages_and_what_the_host_copies_have_beside_them() {
    let bounds = |ones: &[(usize, u64)], groups: &[&[usize]]| tile_layout_bounds(ones, groups.iter().copied());
    // Two targets on the same two pages, one of them a page larger on the host.
    assert_eq!(bounds(&[(0, 2), (0, 3)], &[&[0, 1], &[0, 1]]), (3, 3));
    // Both a page larger: they may share that page or not.
    assert_eq!(bounds(&[(0, 3), (0, 3)], &[&[0, 1], &[0, 1]]), (3, 4));
    // A page under a target and a buffer in heaps of their own is there twice.
    assert_eq!(bounds(&[(0, 1), (2, 1)], &[&[0, 1]]), (2, 2));
    // A page named twice by one member gives it one page; the other is its own.
    assert_eq!(bounds(&[(0, 2)], &[&[0, 0]]), (2, 2));
    // A host copy smaller than its title memory takes no more than it needs.
    assert_eq!(bounds(&[(1, 1)], &[&[0], &[0]]), (1, 1));
    assert_eq!(bounds(&[], &[]), (0, 0));
}

/// Two copies of one page each, on title pages A and A + B: on A both share a page, with the
/// second on B they do not. The bounds have both, whichever page comes first.
#[test]
fn the_bounds_of_a_tile_layout_do_not_depend_on_the_order_of_the_title_pages() {
    let bounds = |ones: &[(usize, u64)], groups: &[&[usize]]| tile_layout_bounds(ones, groups.iter().copied());
    let ones = [(0, 1), (0, 1)];
    assert_eq!(bounds(&ones, &[&[0, 1], &[1]]), (1, 2));
    assert_eq!(bounds(&ones, &[&[1], &[0, 1]]), (1, 2));
    // Three copies on pages A to D, by hand: 0 has all of A and B; 1 has one page for B or C;
    // 2 has two pages for C and D and A. The least is A, B and one more for 2; the most is all
    // four title pages.
    let ones = [(0, 2), (0, 1), (0, 2)];
    let mut pages: [&[usize]; 4] = [&[0, 2], &[0, 1], &[1, 2], &[2]];
    for _ in 0..4 {
        pages.rotate_left(1);
        assert_eq!(bounds(&ones, &pages), (3, 4), "{pages:?}");
        pages.swap(0, 2);
        assert_eq!(bounds(&ones, &pages), (3, 4), "{pages:?}");
    }
}

/// The layout of reservation `range`, the pool's `placement`th, for
/// `members` (module comment).
fn lay_out(
    members: &BTreeMap<usize, Member>,
    range: (usize, usize),
    placement: u64,
    one_heap: bool,
) -> Result<Layout, Why> {
    let host = crate::host::host().ok_or(Why::NoHeap)?;
    let pages = crate::regions::pool_pages(range.0, range.1).ok_or(Why::Busy)?;
    struct One {
        address: usize,
        span: PageSpan,
        desc: D3D12_RESOURCE_DESC,
        size: u64,
        alignment: u64,
        heap: usize,
    }
    let mut ones: Vec<One> = Vec::new();
    for (&address, m) in members.range(range.0..range.1) {
        // One the title gave no pages has no memory of the pool's.
        let Some(span) = member_page_span(&pages, address, m.end) else { continue };
        let (size, alignment) = if m.desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER {
            (m.desc.Width.next_multiple_of(PAGE as u64), PAGE as u64)
        } else {
            // SAFETY: a plain query on a live device.
            let info = unsafe { host.device.GetResourceAllocationInfo(0, &[m.desc]) };
            if info.SizeInBytes == u64::MAX || info.Alignment == 0 {
                continue;
            }
            // What it takes made castable, where the host says: no less
            // than that.
            let castable = castable_info(host, &m.desc, &m.casts);
            (
                info.SizeInBytes.max(castable.map_or(0, |c| c.0)),
                info.Alignment.max(castable.map_or(0, |c| c.1)).max(PAGE as u64),
            )
        };
        ones.push(One { address, span, desc: m.desc, size, alignment, heap: if one_heap { 0 } else { kind(&m.desc) } });
    }
    let own: u64 = ones.iter().map(|o| o.size).sum();
    // The figure [`crate::cardmem::share_pool_of`] goes by, for every run:
    // read once, so the line states the budget the decision was made on.
    let budget = crate::cardmem::figures().map(|f| f.budget);
    let said = format!(
        "alias pool: {} members, {} MiB with separate allocations ({}% of the card's budget of {} MiB)",
        ones.len(),
        own >> 20,
        (u128::from(own) * 100).checked_div(u128::from(budget.unwrap_or(0))).unwrap_or(0),
        budget.unwrap_or(0) >> 20,
    );
    let Some(why) = crate::cardmem::share_pool_of(own, budget) else {
        tracing::info!("{said}: not shared, neither card budget nor live commit headroom triggered sharing");
        return Err(Why::Room);
    };
    // Separate allocations need no page relation. In the shared case use
    // the same snapshot and only the members that passed allocation checks.
    let by_page = page_groups(&pages, ones.iter().map(|one| one.span), HashMap::new());
    // For the line at the end: by the kind of heap, not by the part of it a member is in.
    let takes: Vec<(usize, u64)> = ones.iter().map(|o| (o.heap, o.size.div_ceil(PAGE as u64))).collect();
    let words_per_row = ones.len().div_ceil(SHARE_WORD_BITS);
    let share_bits = page_share_bits(ones.len(), by_page.values().map(Vec::as_slice));
    // Largest first, each at the lowest offset (0, or the end of one
    // placed) where everything placed that it would overlap shares a page
    // with it.
    let mut order: Vec<usize> = (0..ones.len()).collect();
    order.sort_by_key(|&i| (std::cmp::Reverse(ones[i].size), ones[i].address));
    let heaps_n = if one_heap { 1 } else { 3 };
    let mut placed: Vec<PackedHeap> = (0..heaps_n).map(|_| PackedHeap::default()).collect();
    let mut offsets = vec![0u64; ones.len()];
    for &i in &order {
        let one = &ones[i];
        let share_row = &share_bits[i * words_per_row..(i + 1) * words_per_row];
        offsets[i] = placed[one.heap].place(i, one.size, one.alignment, share_row).ok_or(Why::NoHeap)?;
    }
    let flags: [D3D12_HEAP_FLAGS; 3] = if one_heap {
        [D3D12_HEAP_FLAG_NONE; 3]
    } else {
        [D3D12_HEAP_FLAG_ALLOW_ONLY_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_NON_RT_DS_TEXTURES, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS]
    };
    // Each kind's heap in parts of at most [`heap_most`]; what a member
    // overlaps stays as it was laid out.
    let most = heap_most();
    let mut kinds: Vec<usize> = Vec::new();
    let mut parts: Vec<Vec<(u64, u64, usize)>> = Vec::new();
    // The heap each member ends up in; `One::heap` stays its kind, of which there are three.
    let mut part_of = vec![0usize; ones.len()];
    for (kind, packed) in placed.into_iter().enumerate() {
        let there = packed.ranges.iter().map(|p| (p.from, p.to, p.member)).collect();
        for part in in_parts(there, |i| ones[i].alignment, most) {
            for &(from, _, i) in &part {
                offsets[i] = from;
                part_of[i] = parts.len();
            }
            kinds.push(kind);
            parts.push(part);
        }
    }
    let mut heaps: Vec<ID3D12Heap> = Vec::new();
    let mut held = 0u64;
    for (n, there) in parts.iter().enumerate() {
        let top = there.iter().map(|p| p.1).max().unwrap_or(0);
        let alignment = there.iter().map(|p| ones[p.2].alignment).max().unwrap_or(PAGE as u64);
        let desc = D3D12_HEAP_DESC {
            SizeInBytes: packed_heap_size(top, PAGE as u64, alignment).ok_or(Why::NoHeap)?,
            Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
            Alignment: alignment,
            Flags: flags[kinds[n]],
        };
        let mut heap: Option<ID3D12Heap> = None;
        // SAFETY: plain creation.
        let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
        let Some(heap) = made.as_ref().ok().and(heap) else {
            tracing::warn!(
                error = ?made.err(),
                bytes = desc.SizeInBytes,
                "alias pool: no heap for its host copies: each gets memory of its own"
            );
            return Err(Why::NoHeap);
        };
        crate::hostmem::heap(crate::hostmem::Pool::AliasPool, &heap);
        // The pool's members are the title's render targets and depth
        // buffers; with a host copy each they are committed and tagged by
        // `crate::resource` (`residency::for_texture_flags`), placed here
        // they take their heap's priority, which is theirs (high) unless
        // turned off (`residency::alias_pool`, LARP_RESIDENCY_ALIAS_POOL=0).
        if crate::residency::alias_pool() {
            crate::residency::set_heap(&host.device, &heap, crate::residency::Priority::Critical);
        }
        crate::host::name(&heap, || format!("the alias pool {:#x}+{:#x}, heap {n}", range.0, range.1 - range.0));
        held += desc.SizeInBytes;
        heaps.push(heap);
    }
    COUNT[LAID_OUT].fetch_add(1, Relaxed);
    LAST[0].store(ones.len() as u64, Relaxed);
    LAST[1].store(own, Relaxed);
    LAST[2].store(held, Relaxed);
    tracing::info!("{said}: shared in {} MiB of {} heap(s), {why}", held >> 20, heaps.len());
    let (least, most) = tile_layout_bounds(&takes, by_page.values().map(Vec::as_slice));
    tracing::info!(
        "alias pool: the title's own pages under these members are {} MiB; a layout by 64 KiB tiles would take at least \
         {} and at most {} MiB, this one takes {} MiB",
        (by_page.len() * PAGE) >> 20,
        (least * PAGE as u64) >> 20,
        (most * PAGE as u64).div_ceil(1 << 20),
        held >> 20,
    );
    let places = ones
        .iter()
        .enumerate()
        .map(|(i, o)| (o.address, Place { heap: part_of[i], offset: offsets[i], desc: o.desc }))
        .collect();
    Ok(Layout { range, placement, heaps, places })
}

/// The most bytes of one heap of the pool where members can be told apart
/// into several (`LARP_ALIAS_HEAP_MAX_MB`): [`HEAP_MOST_MB`] unless said
/// otherwise, `u64::MAX` for one heap of any size.
fn heap_most() -> u64 {
    static MOST: OnceLock<u64> = OnceLock::new();
    *MOST.get_or_init(|| heap_most_of(std::env::var("LARP_ALIAS_HEAP_MAX_MB").ok().as_deref()))
}

/// Windows moves a heap off the card whole or not at all, and one of the
/// pool's size may find no place on a card whose memory is in pieces.
const HEAP_MOST_MB: u64 = 512;

/// The largest alignment a heap has (multisampled targets, 4 MiB). A heap's
/// size is rounded up to its alignment, so the limit is a multiple of it.
const HEAP_ALIGNMENT_MOST: u64 = 4 << 20;
const _: () = assert!((HEAP_MOST_MB << 20).is_multiple_of(HEAP_ALIGNMENT_MOST));

/// [`heap_most`] for the variable's value.
fn heap_most_of(value: Option<&str>) -> u64 {
    match value.map(str::trim).filter(|v| !v.is_empty()) {
        None => HEAP_MOST_MB << 20,
        Some(v) => match v.parse::<u64>() {
            Ok(0) => u64::MAX,
            Ok(mb) => (mb.clamp(64, 1 << 20) << 20) & !(HEAP_ALIGNMENT_MOST - 1),
            Err(_) => {
                tracing::warn!(value = v, "LARP_ALIAS_HEAP_MAX_MB is no number of megabytes: {HEAP_MOST_MB} stands");
                HEAP_MOST_MB << 20
            }
        },
    }
}

/// `there`, the members of one heap (from, to, member), in as many heaps as
/// keep each at `most` bytes where that can be: cut only between members with
/// none lying across, so those that overlap stay in one heap at the same
/// distance from each other. Members that hang together past `most` get a
/// heap of their own size. An empty heap stays one empty heap.
fn in_parts(
    mut there: Vec<(u64, u64, usize)>,
    alignment: impl Fn(usize) -> u64,
    most: u64,
) -> Vec<Vec<(u64, u64, usize)>> {
    if there.iter().all(|&(_, to, _)| to <= most) {
        return vec![there];
    }
    there.sort_unstable();
    let mut parts: Vec<Vec<(u64, u64, usize)>> = Vec::new();
    // Where the last heap is filled to.
    let mut filled = 0u64;
    let mut rest = there.as_slice();
    while let Some(&(from, mut to, _)) = rest.first() {
        // The run of members that hang together, from `from` up to `to`.
        let mut n = 1;
        while n < rest.len() && rest[n].0 < to {
            to = to.max(rest[n].1);
            n += 1;
        }
        let (run, after) = rest.split_at(n);
        rest = after;
        // Moved by whole multiples of its largest alignment, so every member
        // of it stays aligned.
        let unit = run.iter().map(|r| alignment(r.2)).max().unwrap_or(1).max(1);
        let rest_of_unit = from % unit;
        let mut at = filled.saturating_sub(rest_of_unit).next_multiple_of(unit) + rest_of_unit;
        if parts.is_empty() || at + (to - from) > most {
            parts.push(Vec::new());
            at = rest_of_unit;
        }
        if let Some(part) = parts.last_mut() {
            part.extend(run.iter().map(|&(a, b, i)| (a - from + at, b - from + at, i)));
        }
        filled = at + (to - from);
    }
    parts
}

/// The size and alignment of a texture of `desc` made castable to `casts`,
/// where there are any and the host has the call that says.
pub(crate) fn castable_info(host: &crate::host::Host, desc: &D3D12_RESOURCE_DESC, casts: &[u32]) -> Option<(u64, u64)> {
    use windows::Win32::Graphics::Direct3D12::{D3D12_MIP_REGION, D3D12_RESOURCE_DESC1, ID3D12Device12};
    use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT;
    use windows::core::Interface;
    if casts.is_empty() {
        return None;
    }
    let device: ID3D12Device12 = host.device.cast().ok()?;
    let desc1 = D3D12_RESOURCE_DESC1 {
        Dimension: desc.Dimension,
        Alignment: desc.Alignment,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: desc.DepthOrArraySize,
        MipLevels: desc.MipLevels,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Layout: desc.Layout,
        Flags: desc.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    let formats: Vec<DXGI_FORMAT> = casts.iter().map(|&f| DXGI_FORMAT(f as i32)).collect();
    let (count, list) = (formats.len() as u32, formats.as_ptr());
    // SAFETY: one description, its one list of `count` formats.
    let info = unsafe { device.GetResourceAllocationInfo3(0, 1, &desc1, Some(&count), Some(&list), None) };
    (info.SizeInBytes != u64::MAX && info.Alignment != 0).then_some((info.SizeInBytes, info.Alignment))
}

/// The diagnostics report's line.
#[cfg(feature = "diagnostics")]
pub(crate) fn report() {
    let c: [u64; COUNTS] = std::array::from_fn(|i| COUNT[i].load(Relaxed));
    let members = state().as_ref().map_or(0, |s| s.members.len());
    tracing::debug!(
        "memory of the alias pool, shared on the host (on: {}): {members} title objects in it now; layouts made {}, the last \
         of {} members, {} MB with memory of its own each, {} MB in its heaps; host copies placed in a heap since the start: \
         {} textures, {} buffers; made with memory of their own: {} not in the layout (made after it), {} of another \
         description than laid out, {} whose placement the host refused (each expected 0); layouts put off because the \
         pages' table was busy {}, heaps refused {}, replaced layouts evicted {}, evictions skipped or failed {}",
        u8::from(crate::cardmem::share_pool()),
        c[LAID_OUT],
        LAST[0].load(Relaxed),
        LAST[1].load(Relaxed) >> 20,
        LAST[2].load(Relaxed) >> 20,
        c[PLACED_TEXTURES],
        c[PLACED_BUFFERS],
        c[LATE],
        c[UNLIKE],
        c[REFUSED],
        c[BUSY],
        c[NO_HEAP],
        c[EVICTED],
        c[NOT_EVICTED],
    );
}

#[cfg(test)]
mod kind_tests {
    use super::*;
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_RESOURCE_DIMENSION_TEXTURE2D, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAGS,
    };

    fn texture(flags: D3D12_RESOURCE_FLAGS) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Flags: flags, ..Default::default() }
    }

    /// On a host whose heaps hold one kind, a member with the render target
    /// flag added to its unordered access goes to the targets' heap.
    #[test]
    fn a_member_with_the_render_target_flag_goes_to_the_targets_heap() {
        let unordered = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        assert_eq!(kind(&texture(unordered)), 1);
        assert_eq!(kind(&texture(D3D12_RESOURCE_FLAGS(unordered.0 | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0))), 0);
        assert_eq!(kind(&buffer_desc(1 << 16)), 2);
    }

    /// The pool places a copy only where the description it is asked for has
    /// the flags of the member's, so the flag added to one must be added to
    /// the other.
    #[test]
    fn the_flags_of_a_description_tell_two_members_apart() {
        let unordered = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let flagged = texture(D3D12_RESOURCE_FLAGS(unordered.0 | D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET.0));
        assert!(same(&flagged, &flagged));
        assert!(!same(&flagged, &texture(unordered)));
    }
}

#[cfg(test)]
mod heap_parts_tests {
    use super::{HEAP_ALIGNMENT_MOST, heap_most_of, in_parts};

    const MB: u64 = 1 << 20;
    const KB64: u64 = 64 << 10;

    #[test]
    fn the_largest_heap_is_512_mb_unless_said_otherwise() {
        for unset in [None, Some(""), Some("  "), Some("many"), Some("-1")] {
            assert_eq!(heap_most_of(unset), 512 * MB, "{unset:?}");
        }
        assert_eq!(heap_most_of(Some("0")), u64::MAX);
        assert_eq!(heap_most_of(Some(" 1024 ")), 1024 * MB);
        assert_eq!(heap_most_of(Some("1")), 64 * MB);
        assert!(heap_most_of(Some("18446744073709551615")) < u64::MAX);
    }

    /// The size a heap is made with, rounded up to its alignment, keeps the
    /// limit as well.
    #[test]
    fn a_limit_between_alignments_holds_for_the_rounded_heap() {
        for mb in [64, 65, 66, 67, 68, 1023] {
            let most = heap_most_of(Some(&mb.to_string()));
            assert!(most <= mb * MB && most > (mb - 4) * MB, "{mb}");
            // Members of 1 MB that do not overlap: the parts are filled up to the limit.
            let there: Vec<_> = (0..200).map(|i| (i as u64 * 4 * MB, i as u64 * 4 * MB + MB, i)).collect();
            for part in in_parts(there, |_| HEAP_ALIGNMENT_MOST, most) {
                let top = part.iter().map(|p| p.1).max().unwrap();
                assert!(top.next_multiple_of(HEAP_ALIGNMENT_MOST) <= mb * MB, "{mb}");
            }
        }
    }

    #[test]
    fn a_heap_that_fits_is_left_as_it_was_laid_out() {
        let there = vec![(100 * MB, 500 * MB, 1), (0, 512 * MB, 0)];
        assert_eq!(in_parts(there.clone(), |_| KB64, 512 * MB), [there]);
        assert_eq!(in_parts(vec![], |_| KB64, 512 * MB), [vec![]]);
        let big = vec![(0, 3249 * MB, 0)];
        assert_eq!(in_parts(big.clone(), |_| KB64, u64::MAX), [big]);
    }

    /// Before and after, the same pairs share the same bytes, every member is
    /// there once with its size and its alignment, and no heap passes the
    /// limit but one whose members all hang together.
    #[test]
    fn members_overlap_after_the_cut_as_they_did_before() {
        let alignment = |i: usize| if i % 5 == 2 { 4 * MB } else { KB64 };
        // A layout of 60 members, some over the one before, some apart.
        let mut there = Vec::new();
        let (mut end, mut seed) = (0u64, 7u64);
        for i in 0..60usize {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let size = (seed >> 32) % (90 * MB) + KB64;
            let back = if i % 3 == 0 { 0 } else { size / 2 };
            let from = end.saturating_sub(back).next_multiple_of(alignment(i));
            there.push((from, from + size, i));
            end = end.max(from + size);
        }
        // One larger than any heap may be.
        there.push((end.next_multiple_of(4 * MB), end.next_multiple_of(4 * MB) + 700 * MB, 60));
        let parts = in_parts(there.clone(), alignment, 512 * MB);
        assert!(parts.len() > 2);
        let mut found = vec![None; there.len()];
        for (heap, part) in parts.iter().enumerate() {
            for &(from, to, i) in part {
                assert!(found[i].replace((heap, from, to)).is_none(), "member {i} twice");
            }
            let top = part.iter().map(|p| p.1).max().unwrap();
            assert!(top <= 512 * MB || part.len() == 1, "heap {heap} of {} MB", top / MB);
        }
        let shared = |a: (u64, u64), b: (u64, u64)| a.1.min(b.1).saturating_sub(a.0.max(b.0));
        for &(from, to, i) in &there {
            let (heap, a, b) = found[i].expect("every member has a place");
            assert_eq!(b - a, to - from);
            assert_eq!(a % alignment(i), 0, "member {i}");
            for &(f, t, j) in &there {
                let (other, c, d) = found[j].unwrap();
                let now = if other == heap { shared((a, b), (c, d)) } else { 0 };
                assert_eq!(now, shared((from, to), (f, t)), "members {i} and {j}");
            }
        }
    }
}

#[cfg(test)]
mod page_share_bits_tests {
    use super::{SHARE_WORD_BITS, page_share_bits};

    fn shares(bits: &[u64], words_per_row: usize, i: usize, j: usize) -> bool {
        bits[i * words_per_row + j / SHARE_WORD_BITS] & (1u64 << (j % SHARE_WORD_BITS)) != 0
    }

    #[test]
    fn matches_the_direct_pairwise_page_relation_across_word_boundaries() {
        let members: usize = 130;
        let groups = vec![
            vec![64, 1, 63, 64],
            vec![1, 2, 65],
            vec![64, 65, 129],
            vec![],
            vec![3],
        ];
        let words_per_row = members.div_ceil(SHARE_WORD_BITS);
        let actual = page_share_bits(members, groups.iter().map(Vec::as_slice));
        let mut expected = vec![vec![false; members]; members];
        for group in &groups {
            for &i in group {
                for &j in group {
                    expected[i][j] = i != j;
                }
            }
        }
        for i in 0..members {
            for j in 0..members {
                assert_eq!(shares(&actual, words_per_row, i, j), expected[i][j], "pair ({i}, {j})");
            }
        }
    }

    #[test]
    fn relation_is_symmetric_but_not_transitive() {
        let groups = vec![vec![0, 1], vec![1, 2]];
        let bits = page_share_bits(3, groups.iter().map(Vec::as_slice));
        assert!(shares(&bits, 1, 0, 1));
        assert!(shares(&bits, 1, 1, 0));
        assert!(shares(&bits, 1, 1, 2));
        assert!(shares(&bits, 1, 2, 1));
        assert!(!shares(&bits, 1, 0, 2));
        assert!(!shares(&bits, 1, 2, 0));
        assert!(!shares(&bits, 1, 1, 1));
    }

    #[test]
    fn handles_empty_member_and_page_sets() {
        let no_groups: Vec<Vec<usize>> = Vec::new();
        assert!(page_share_bits(0, no_groups.iter().map(Vec::as_slice)).is_empty());
        assert_eq!(
            page_share_bits(3, std::iter::empty::<&[usize]>()),
            vec![0; 3],
        );
    }
}

#[cfg(test)]
mod packing_tests {
    use super::{PackedHeap, SHARE_WORD_BITS, packed_heap_size, page_share_bits};

    #[derive(Clone, Copy)]
    struct Member {
        size: u64,
        alignment: u64,
        heap: usize,
    }

    fn order(members: &[Member]) -> Vec<usize> {
        let mut order: Vec<_> = (0..members.len()).collect();
        order.sort_by_key(|&i| (std::cmp::Reverse(members[i].size), i));
        order
    }

    /// The previous algorithm, on fixtures with bounded positive alignment
    /// and no arithmetic overflow: enumerate every aligned end and test
    /// every range already placed in its heap, in insertion order.
    fn previous_offsets(members: &[Member], order: &[usize], bits: &[u64]) -> Vec<u64> {
        let words = members.len().div_ceil(SHARE_WORD_BITS);
        let mut placed = [Vec::<(u64, u64, usize)>::new(), Vec::new(), Vec::new()];
        let mut ends = [vec![0u64], vec![0], vec![0]];
        let mut offsets = vec![0; members.len()];
        for &i in order {
            let one = members[i];
            let there = &mut placed[one.heap];
            let share_row = &bits[i * words..(i + 1) * words];
            let at = ends[one.heap].iter().map(|&end| end.next_multiple_of(one.alignment))
                .find(|&at| there.iter().all(|&(from, to, j)| {
                    to <= at || from >= at + one.size
                        || share_row[j / SHARE_WORD_BITS] & (1 << (j % SHARE_WORD_BITS)) != 0
                })).expect("the largest end always fits a bounded fixture");
            offsets[i] = at;
            there.push((at, at + one.size, i));
            let end = at + one.size;
            let ends = &mut ends[one.heap];
            if let Err(spot) = ends.binary_search(&end) {
                ends.insert(spot, end);
            }
        }
        offsets
    }

    fn scan_offsets(members: &[Member], order: &[usize], bits: &[u64]) -> Vec<u64> {
        let words = members.len().div_ceil(SHARE_WORD_BITS);
        let mut heaps: [PackedHeap; 3] = std::array::from_fn(|_| PackedHeap::default());
        let mut offsets = vec![0; members.len()];
        for &i in order {
            let one = members[i];
            offsets[i] = heaps[one.heap].place(i, one.size, one.alignment, &bits[i * words..(i + 1) * words])
                .expect("bounded layout");
        }
        offsets
    }

    fn compare(members: &[Member], groups: &[Vec<usize>]) {
        let order = order(members);
        let bits = page_share_bits(members.len(), groups.iter().map(Vec::as_slice));
        let actual = scan_offsets(members, &order, &bits);
        assert_eq!(actual, previous_offsets(members, &order, &bits));
        // Independent safety oracle: directly inspect page membership for
        // every intersecting pair (not the same bitset as the packer).
        for i in 0..members.len() {
            let a = members[i];
            assert_eq!(actual[i] % a.alignment, 0, "alignment of {i}");
            for j in 0..i {
                let b = members[j];
                if a.heap != b.heap || a.size == 0 || b.size == 0
                    || actual[i] + a.size <= actual[j] || actual[j] + b.size <= actual[i] {
                    continue;
                }
                assert!(groups.iter().any(|g| g.contains(&i) && g.contains(&j)),
                        "unrelated members {i} and {j} overlap");
            }
        }
    }

    #[test]
    fn first_fit_scan_finds_aligned_gaps_and_keeps_sharing_pairwise() {
        let mut heap = PackedHeap::default();
        assert_eq!(heap.place(0, 10, 8, &[0]), Some(0));
        assert_eq!(heap.place(1, 4, 16, &[0]), Some(16));
        assert_eq!(heap.place(2, 4, 4, &[0]), Some(12), "gap before the second member");
        assert_eq!(heap.place(3, 10, 8, &[1]), Some(0), "sharing member 0, not 1 or 2");
        assert_eq!(heap.place(4, 8, 8, &[0]), Some(24));
        assert_eq!(heap.place(5, 0, 8, &[0]), Some(0));
        // Sharing 3 via 0 is not a proof of directly sharing 0 as well.
        assert_eq!(heap.place(6, 8, 8, &[1 << 3]), Some(32));
        assert!(heap.ranges.windows(2).all(|p| p[0].from <= p[1].from));
    }

    #[test]
    fn first_fit_scan_refuses_unrepresentable_offsets_without_mutation() {
        let mut heap = PackedHeap::default();
        assert_eq!(heap.place(0, u64::MAX - 1, 1, &[0]), Some(0));
        let before = heap.ranges.clone();
        assert_eq!(heap.place(1, 4, 4, &[0]), None, "aligned end overflow");
        assert_eq!(heap.ranges, before);
        assert_eq!(heap.place(1, 4, 1, &[0]), None, "candidate end overflow");
        assert_eq!(heap.ranges, before);
        assert_eq!(heap.place(1, 1, 0, &[0]), None);
        assert_eq!(heap.ranges, before);
        assert_eq!(heap.place(1, 4, 4, &[1]), Some(0), "valid compatible placement");
    }

    #[test]
    fn first_fit_scan_handles_nested_compatible_and_incompatible_ranges() {
        let mut heap = PackedHeap::default();
        assert_eq!(heap.place(0, 32, 8, &[0]), Some(0));
        assert_eq!(heap.place(1, 8, 4, &[1]), Some(0));
        // Starts tie but ends are in descending order. Sharing the outer
        // does not imply sharing the inner, which forces the start past 8.
        assert_eq!(heap.place(2, 12, 4, &[1]), Some(8));
        // Shares the outer and inner but not member 2; 20 rounds up to 24.
        assert_eq!(heap.place(3, 14, 8, &[3]), Some(24));
        // The largest incompatible end is 38, beyond the outer's end 32.
        // Advancing at both conflicts gives the lowest 16-aligned gap, 48.
        assert_eq!(heap.place(4, 4, 16, &[0]), Some(48));
        assert_eq!(heap.ranges.iter().map(|p| p.to).collect::<Vec<_>>(), [32, 8, 20, 38, 52]);
        assert_eq!(packed_heap_size(52, 16, 16), Some(64));
    }

    #[test]
    fn packed_heap_rounding_refuses_overflow_at_either_stage() {
        assert_eq!(packed_heap_size(0, 64, 256), Some(256));
        assert_eq!(packed_heap_size(64, 64, 64), Some(64));
        assert_eq!(packed_heap_size(65, 64, 128), Some(128));
        assert_eq!(packed_heap_size(129, 64, 128), Some(256));
        assert_eq!(packed_heap_size(u64::MAX - 127, 64, 128), Some(u64::MAX - 127));
        assert_eq!(packed_heap_size(u64::MAX - 1, 64, 64), None, "page rounding overflows");
        assert_eq!(packed_heap_size(u64::MAX - 63, 64, 128), None, "member alignment overflows");
        assert_eq!(packed_heap_size(1, 0, 64), None);
        assert_eq!(packed_heap_size(1, 64, 0), None);
    }

    #[test]
    fn first_fit_scan_matches_endpoint_oracle_across_heaps_and_word_boundaries() {
        let mut state = 0x725d_609a_41c8_ae91u64;
        let random = |s: &mut u64| {
            *s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
            (*s >> 32) as usize
        };
        compare(&[], &[]);
        for case in 0..96 {
            let n = if case == 0 { 130 } else { random(&mut state) % 131 + 1 };
            let members: Vec<_> = (0..n).map(|_| Member {
                size: (random(&mut state) % 65) as u64,
                alignment: 1 << (random(&mut state) % 6),
                heap: random(&mut state) % 3,
            }).collect();
            let groups: Vec<Vec<usize>> = (0..n * 2).map(|_| {
                let size = random(&mut state) % 8;
                (0..size).map(|_| random(&mut state) % n).collect()
            }).collect();
            compare(&members, &groups);
        }
        // Dense and empty relations force the two opposite placement paths.
        let members = vec![Member { size: 64, alignment: 64, heap: 0 }; 130];
        compare(&members, &[]);
        compare(&members, &[(0..130).collect()]);
    }

    /// Compare only placement, with identical already-prepared sharing
    /// bits, largest-first order, same offsets and no D3D12 calls.
    /// cargo test --locked --release -p larp-gpu --lib first_fit_scan_component_bench -- --ignored --nocapture --test-threads=1
    #[test]
    #[ignore = "component benchmark; run release on a quiet machine"]
    fn first_fit_scan_component_bench() {
        use std::{hint::black_box, time::Instant};
        const PAIRS: usize = 7;
        for n in [530usize, 644] {
            for case in ["independent", "local-sharing", "all-sharing", "mixed-heaps-alignment"] {
                let groups: Vec<Vec<usize>> = match case {
                    "independent" => Vec::new(),
                    "local-sharing" | "mixed-heaps-alignment" => (0..n).step_by(4).map(|start| (start..(start + 8).min(n)).collect()).collect(),
                    _ => vec![(0..n).collect()],
                };
                let members = if case == "mixed-heaps-alignment" {
                    (0..n).map(|i| {
                        let alignment = [64 * 1024u64, 128 * 1024, 4 * 1024 * 1024][i % 3];
                        Member { size: alignment * (1 + (i % 7) as u64), alignment, heap: (i / 3) % 3 }
                    }).collect()
                } else {
                    vec![Member { size: 64 * 1024, alignment: 64 * 1024, heap: 0 }; n]
                };
                let order = order(&members);
                let bits = page_share_bits(n, groups.iter().map(Vec::as_slice));
                let expected = previous_offsets(&members, &order, &bits);
                let old = || {
                    let start = Instant::now();
                    let offsets = previous_offsets(black_box(&members), black_box(&order), black_box(&bits));
                    let ms = start.elapsed().as_secs_f64() * 1000.0;
                    assert_eq!(offsets, expected);
                    ms
                };
                let new = || {
                    let start = Instant::now();
                    let offsets = scan_offsets(black_box(&members), black_box(&order), black_box(&bits));
                    let ms = start.elapsed().as_secs_f64() * 1000.0;
                    assert_eq!(offsets, expected);
                    ms
                };
                let mut old_ms = [0.0; PAIRS];
                let mut new_ms = [0.0; PAIRS];
                for i in 0..PAIRS {
                    if i % 2 == 0 {
                        (old_ms[i], new_ms[i]) = (old(), new());
                    } else {
                        new_ms[i] = new();
                        old_ms[i] = old();
                    }
                }
                old_ms.sort_by(f64::total_cmp);
                new_ms.sort_by(f64::total_cmp);
                println!("{n} {case}: layout ms old {:.3} [{:.3}..{:.3}] new {:.3} [{:.3}..{:.3}], exact offsets",
                    old_ms[PAIRS / 2], old_ms[0], old_ms[PAIRS - 1],
                    new_ms[PAIRS / 2], new_ms[0], new_ms[PAIRS - 1]);
            }
        }
    }
}

#[cfg(test)]
mod page_share_bits_bench {
    use super::{SHARE_WORD_BITS, page_share_bits};

    /// Benchmark the old byte-per-pair matrix against the row bitset.
    /// Run with `cargo test --release -p larp-gpu --lib page_share_bits_bench::bench_page_share_bits_vs_bool_matrix -- --ignored --nocapture`.
    #[test]
    #[ignore = "manual performance benchmark"]
    fn bench_page_share_bits_vs_bool_matrix() {
        use std::hint::black_box;
        use std::time::Instant;

        for members in [530usize, 4096usize] {
            let group_count = (members - 8).div_ceil(4) + 1;
            let groups: Vec<Vec<usize>> = (0..group_count)
                .map(|group| {
                    let start = group * 4;
                    (start..(start + 8).min(members)).collect()
                })
                .collect();
            let iterations = 100;

            let started = Instant::now();
            for _ in 0..iterations {
                let mut matrix = vec![vec![false; members]; members];
                for group in &groups {
                    for &i in group {
                        for &j in group {
                            matrix[i][j] = i != j;
                        }
                    }
                }
                black_box(matrix);
            }
            let bool_elapsed = started.elapsed();

            let started = Instant::now();
            for _ in 0..iterations {
                black_box(page_share_bits(members, groups.iter().map(Vec::as_slice)));
            }
            let bit_elapsed = started.elapsed();
            let bool_bytes = members * members * std::mem::size_of::<bool>();
            let bit_bytes =
                members * members.div_ceil(SHARE_WORD_BITS) * std::mem::size_of::<u64>();
            eprintln!(
                "members={members}, groups={}, stride=4, max_group=8, iterations={iterations}: bool={bool_elapsed:?} ({bool_bytes} bytes), bitset={bit_elapsed:?} ({bit_bytes} bytes), speedup={:.2}x",
                groups.len(),
                bool_elapsed.as_secs_f64() / bit_elapsed.as_secs_f64(),
            );
        }
    }
}

#[cfg(test)]
mod lazy_page_tests {
    use super::{member_page_span, page_groups, page_share_bits, PAGE};
    use std::{collections::{HashMap, hash_map::RandomState}, hint::black_box, time::Instant};

    type Page = (usize, [usize; 2]);
    type Groups = HashMap<[usize; 2], Vec<usize>>;
    type Candidate = (usize, usize, bool);

    // Prior eager behavior, with allocation information validity injected.
    fn eager(pages: &[Page], candidates: &[Candidate], share: bool, hash: RandomState) -> (Vec<usize>, Groups) {
        let mut accepted = Vec::new();
        let mut groups = HashMap::with_hasher(hash);
        for (i, &(from, to, valid)) in candidates.iter().enumerate() {
            let first = pages.partition_point(|p| p.0 < from & !(PAGE - 1));
            let mut any = false;
            for &(_, page) in pages[first..].iter().take_while(|p| p.0 < to) {
                groups.entry(page).or_insert_with(Vec::new).push(accepted.len());
                any = true;
            }
            if !any { continue; }
            if !valid {
                groups.values_mut().for_each(|v| v.retain(|&j| j != accepted.len()));
                continue;
            }
            accepted.push(i);
        }
        if !share { groups = HashMap::with_hasher(groups.hasher().clone()); }
        (accepted, groups)
    }

    fn lazy(pages: &[Page], candidates: &[Candidate], share: bool, hash: RandomState) -> (Vec<usize>, Groups) {
        let ones: Vec<_> = candidates.iter().enumerate().filter_map(|(i, &(from, to, valid))| {
            let span = member_page_span(pages, from, to)?;
            valid.then_some((i, span))
        }).collect();
        let groups = if share {
            page_groups(pages, ones.iter().map(|one| one.1), HashMap::with_hasher(hash))
        } else {
            HashMap::with_hasher(hash)
        };
        (ones.iter().map(|one| one.0).collect(), groups)
    }

    fn compare(pages: &[Page], members: &[Candidate]) {
        let hash = RandomState::new();
        for share in [false, true] {
            let (old_members, mut old) = eager(pages, members, share, hash.clone());
            let (members, new) = lazy(pages, members, share, hash.clone());
            assert_eq!(old_members, members);
            assert_eq!(
                page_share_bits(members.len(), old.values().map(Vec::as_slice)),
                page_share_bits(members.len(), new.values().map(Vec::as_slice)),
            );
            old.retain(|_, group| !group.is_empty());
            assert_eq!(old, new);
        }
    }

    #[test]
    fn page_groups_keep_accepted_indices_across_holes_and_invalid_allocations() {
        let pages = [(0,[1,5]),(PAGE,[2,6]),(3*PAGE,[1,5]),(4*PAGE,[7,3]),(5*PAGE,[1,5])];
        let members = [
            (3,PAGE,true),
            (PAGE,4*PAGE,false),
            (2*PAGE,3*PAGE,true), // absent mapping
            (3*PAGE+1,6*PAGE,true), // same physical page twice
            (4*PAGE,5*PAGE,false), // removes provisional index
            (5*PAGE,6*PAGE,true), // reuses index, not rejected member's pages
        ];
        compare(&pages, &members);
        let (ones, groups) = lazy(&pages, &members, true, RandomState::new());
        assert_eq!(ones, [0,3,5]);
        assert_eq!(groups.get(&[1,5]).unwrap(), &[0,1,1,2]);
        assert_eq!(groups.get(&[7,3]).unwrap(), &[1]);
        assert!(!groups.contains_key(&[2,6]));
        compare(&[], &members);
        compare(&pages, &[]);
        compare(&pages, &[(0,PAGE,false)]);
        assert!(lazy(&pages, &members, false, RandomState::new()).1.is_empty());
    }

    #[test]
    fn page_groups_match_eager_seeded_fixture() {
        let mut state = 12345678u32;
        let mut rand = |n: usize| { state = state.wrapping_mul(1664525).wrapping_add(1013904223); state as usize % n };
        for _ in 0..1000 {
            let mut pages = Vec::new();
            for i in 0..64 {
                if rand(10) > 2 { pages.push((i*PAGE, [rand(10),rand(16)])); }
            }
            let mut members = Vec::new();
            let mut a = 0;
            for _ in 0..48 {
                a += 1 + rand(PAGE*2);
                members.push((a, a + rand(PAGE*5), rand(7) > 1));
            }
            compare(&pages, &members);
        }
    }

    #[test]
    #[ignore = "component benchmark; run optimized on a quiet machine"]
    fn lazy_page_groups_component_bench() {
        // Same immutable snapshot and hash seed. No device/allocator or
        // physical memory measurement. Include short and heavily aliased
        // shared groups, plus invalid allocations that formerly scanned all keys.
        for (label, pages_n, pages_per, keys, reject_every, share) in [
            ("room",5760,12,5760,0,false),
            ("shared-unique",5760,12,5760,0,true),
            ("shared-rejected",5760,12,5760,4,true),
            ("shared-dense",5760,12,24,0,true),
            ("shared-single-page",480,1,480,0,true),
        ] {
            let pages: Vec<_> = (0..pages_n).map(|i|(i*PAGE,[i%keys,0])).collect();
            let members: Vec<_> = (0..pages_n/pages_per).map(|i|
                (i*pages_per*PAGE,(i+1)*pages_per*PAGE,reject_every==0 || i%reject_every != reject_every-1)
            ).collect();
            compare(&pages,&members);
            let hash = RandomState::new();
            let mut old = Vec::new();
            let mut new = Vec::new();
            for pair in 0..9 {
                for lazy_path in [pair%2!=0,pair%2==0] {
                    let start = Instant::now();
                    let out = if lazy_path {
                        lazy(black_box(&pages), black_box(&members), share, hash.clone())
                    } else {
                        eager(black_box(&pages), black_box(&members), share, hash.clone())
                    };
                    black_box(out); // include deallocation in measured work
                    let ns = start.elapsed().as_nanos();
                    if lazy_path { new.push(ns); } else { old.push(ns); }
                }
            }
            old.sort_unstable(); new.sort_unstable();
            println!("{label}: eager {:.3} [{:.3}..{:.3}] ms lazy {:.3} [{:.3}..{:.3}] ms",
                     old[4] as f64/1e6,old[0] as f64/1e6,old[8] as f64/1e6,
                     new[4] as f64/1e6,new[0] as f64/1e6,new[8] as f64/1e6);
        }
    }
}
