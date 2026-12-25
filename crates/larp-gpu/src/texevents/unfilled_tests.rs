//! A placed texture's upload the host has no memory for: what the drain does
//! with it, and what the slots of the texture show until a copy is sent.

use super::*;
use crate::host::alone_in_process::alone;
use crate::pieces::test_support::counted_resource;

/// A 2D texture, 256x256, one slice, one level, RGBA8, linear: its bytes lie in
/// title memory as they do in upload memory.
pub(crate) const KEY: [u32; 14] = [3, 0, 0, 0, 256, 0, 256, 0x1_0001, 28, 1, 0, 1, 0, 0];
const ROW: u32 = 256 * 4;
/// Its bytes, in title memory and in upload memory.
pub(crate) const BYTES: usize = 256 * ROW as usize;

/// While set, the host has no upload memory for this process: how often it was
/// asked for some. (Set only in a test's own process.)
static REFUSALS: Mutex<Option<u32>> = Mutex::new(None);

/// Whether the host refuses the upload memory it is asked for now.
pub(super) fn refused() -> bool {
    let mut refusals = REFUSALS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(n) = refusals.as_mut() {
        *n += 1;
    }
    refusals.is_some()
}

/// The host has no upload memory from now on, or has it again and the drains
/// ask for it at once. How often it was asked meanwhile.
pub(crate) fn refuse_uploads(refuse: bool) -> u32 {
    SHORT_UNTIL.store(0, Relaxed);
    let mut refusals = REFUSALS.lock().unwrap_or_else(|e| e.into_inner());
    std::mem::replace(&mut *refusals, refuse.then_some(0)).unwrap_or(0)
}

/// The upload memory made so far is gone: the next upload needs new. (Only when
/// nothing waits and the lists that copy from it have run.)
pub(crate) fn no_memory_left() {
    let old = QUEUE.lock().unwrap_or_else(|e| e.into_inner()).take();
    assert!(old.is_none_or(|q| q.pending.is_empty()), "an upload waits");
}

/// Bytes that differ from row to row and along each.
pub(crate) fn pattern() -> Vec<u8> {
    (0..BYTES).map(|i| (i % 251) as u8 ^ (i / ROW as usize) as u8).collect()
}

/// The whole-level view of a texture of [`KEY`] placed at `address`.
pub(crate) fn view(address: u64) -> View {
    let mut desc = [0; 16];
    desc[..8].copy_from_slice(&[28, 4, 0x1688, 0, 0, 1, 0, 0]);
    (desc[10], desc[11]) = (address as u32, (address >> 32) as u32);
    View::Placed(false, KEY, desc)
}

/// The texture the registry has at `address`.
pub(crate) fn entry(address: u64) -> Option<Arc<Hosted>> {
    with_registry(|r| r.entries.get(&address).map(|e| e.hosted.clone()))
}

/// A made texture an event placed, in the registry until this is dropped.
pub(crate) struct Placed {
    address: u64,
    shape: Arc<Shape>,
    pub(crate) hosted: Arc<Hosted>,
}

impl Placed {
    pub(crate) fn new(address: u64, key: [u32; 14], texture: ID3D12Resource) -> Self {
        let shape = make_shape(&key, 0, false).expect("a plain texture has a layout");
        assert_eq!(shape.size, BYTES);
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        footprint.Footprint.Width = 256;
        footprint.Footprint.Height = 256;
        footprint.Footprint.Depth = 1;
        footprint.Footprint.RowPitch = ROW;
        let footprints = Footprints {
            parts: vec![crate::texture::Part { mip: 0, slice: 0, footprint, rows: 256 }],
            subresources: vec![0],
            total: BYTES as u64,
            #[cfg(all(windows, feature = "diagnostics"))]
            mip_rows: None,
        };
        assert!(shape.footprints.set(Some(footprints)).is_ok());
        let shape = Arc::new(shape);
        let hosted = Hosted::described(D3D12_RESOURCE_DESC::default(), key, NEW);
        hosted.count_made(BYTES as u64, None);
        assert!(hosted.made.set(Some((texture, BYTES as u64))).is_ok());
        let hosted = Arc::new(hosted);
        hosted.enter();
        let entry = Entry {
            key: crate::resource::placed_desc_key(&key),
            first: 0,
            serial: SERIAL.fetch_add(1, Relaxed),
            kind: NEW,
            shape: shape.clone(),
            hosted: hosted.clone(),
            last_write: Default::default(),
            hash: None,
            frame: 0,
            #[cfg(feature = "diagnostics")]
            chain: Default::default(),
        };
        if let Some(old) = with_registry(|r| r.entries.insert(address, entry)) {
            old.hosted.leave();
        }
        Self { address, shape, hosted }
    }

    fn inert(address: u64) -> Self {
        Self::new(address, KEY, counted_resource().0)
    }

    /// Its upload queued, as an event's or a write's of ours is.
    fn send(&self) -> Arc<Late> {
        let late = Late::new(self.hosted.clone(), self.shape.clone(), self.address);
        send_late(late.clone(), 0, None);
        late
    }

    /// The upload read into memory of its own.
    fn read() -> Bytes {
        Bytes::Read(Some(ReadUpload { buffer: counted_resource().0, offset: 0, arena: None, pin: None }), 0)
    }

    fn leave(&self) {
        with_registry(|r| {
            if r.entries.get(&self.address).is_some_and(|e| Arc::ptr_eq(&e.hosted, &self.hosted)) {
                r.remove_entry(self.address);
            }
        });
    }
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.leave();
    }
}

/// Upload memory there is, over `memory`, for as long as it lives.
fn give_arena(memory: &mut Vec<u8>) {
    memory.resize(ARENA as usize, 0);
    let made = crate::staging::PinnedMade::test_arena(counted_resource().0, memory.as_mut_ptr());
    let _first = with_queue(|q| q.uploads.cut_with(PLACEMENT, made, 0).ok().expect("an arena's first cut"));
}

fn is_only(entries: &[(u64, Arc<Hosted>)], placed: &Placed) -> bool {
    matches!(entries, [(address, hosted)] if *address == placed.address && Arc::ptr_eq(hosted, &placed.hosted))
}

/// The upload stays queued, the drain says that its texture has no contents,
/// and the copy goes with the first drain that has memory for it.
#[test]
fn a_first_copy_with_no_upload_memory_goes_with_a_later_drain() {
    alone(module_path!(), "a_first_copy_with_no_upload_memory_goes_with_a_later_drain", &[], || {
        let source = pattern();
        let placed = Placed::inert(source.as_ptr() as u64);
        let mut memory = Vec::new();
        placed.send();
        refuse_uploads(true);
        let drained = take(1).expect("the drain says what it could not fill");
        assert!(drained.uploads.is_empty(), "there is nothing to send");
        assert!(is_only(&drained.unfilled, &placed));
        assert_eq!(test_pending_count(placed.address), 1);
        placed.hosted.drained();
        assert!(placed.hosted.unfilled() && !placed.hosted.copied_before_any_reader());

        // For a time the drains ask for no memory, and have nothing new to say.
        assert_ne!(SHORT_UNTIL.swap(u64::MAX, Relaxed), 0);
        assert!(take(2).is_none());
        assert_eq!(test_pending_count(placed.address), 1);
        assert_eq!(refuse_uploads(true), 1, "asked once, by the first drain");
        // After it they ask again.
        assert!(take(3).is_none());
        assert_eq!(refuse_uploads(false), 1);

        give_arena(&mut memory);
        let drained = take(4).expect("the copy");
        assert!(drained.unfilled.is_empty());
        let [upload] = &drained.uploads[..] else { panic!("{} uploads", drained.uploads.len()) };
        assert!(Arc::ptr_eq(&upload.hosted, &placed.hosted) && upload.address == placed.address);
        let (_, copies) = upload.copies().expect("the texture's bytes");
        let offset = copies[0].1.Offset as usize;
        assert!(memory[offset..offset + BYTES] == source[..], "the title's bytes");
        assert_eq!(test_pending_count(placed.address), 0);
        placed.hosted.set_sent(4);
        assert!(placed.hosted.ready() && !placed.hosted.unfilled());
        drop(drained);
        drop(QUEUE.lock().unwrap().take());
    });
}

/// While the drains ask for no new memory, an upload that fits the memory
/// there is goes all the same.
#[test]
fn an_upload_that_fits_the_memory_there_is_goes_while_none_is_asked_for() {
    alone(module_path!(), "an_upload_that_fits_the_memory_there_is_goes_while_none_is_asked_for", &[], || {
        let source = pattern();
        let placed = Placed::inert(source.as_ptr() as u64);
        let mut memory = Vec::new();
        give_arena(&mut memory);
        refuse_uploads(true);
        SHORT_UNTIL.store(u64::MAX, Relaxed);
        placed.send();
        let drained = take(1).expect("the copy");
        assert!(drained.uploads[0].copies().is_some() && drained.unfilled.is_empty());
        assert_eq!(refuse_uploads(false), 0);
        drop(drained);
        drop(QUEUE.lock().unwrap().take());
    });
}

/// Reuse an arena that became available after an earlier upload refusal,
/// without waiting for the cooldown and without allocating new memory.
#[test]
fn a_deferred_upload_reuses_available_memory_during_cooldown() {
    alone(module_path!(), "a_deferred_upload_reuses_available_memory_during_cooldown", &[], || {
        let source = pattern();
        let placed = Placed::inert(source.as_ptr() as u64);
        let mut memory = Vec::new();
        refuse_uploads(true);
        placed.send();
        let first = take(1).expect("the drain reports the refusal");
        assert!(first.uploads.is_empty() && is_only(&first.unfilled, &placed));
        placed.hosted.drained();
        assert_eq!(test_pending_count(placed.address), 1);

        // A reusable arena becomes available while the retry is still cooled down.
        SHORT_UNTIL.store(u64::MAX, Relaxed);
        give_arena(&mut memory);
        let drained = take(2).expect("the already-deferred upload reuses the arena");
        let [upload] = &drained.uploads[..] else { panic!("{} uploads", drained.uploads.len()) };
        let (_, copies) = upload.copies().expect("the actual copy");
        let offset = copies[0].1.Offset as usize;
        assert_eq!(&memory[offset..offset + BYTES], &source[..]);
        assert_eq!(test_pending_count(placed.address), 0);
        assert!(drained.unfilled.is_empty());
        assert_eq!(refuse_uploads(false), 1, "only the initial make was attempted");
        drop(drained);
        drop(QUEUE.lock().unwrap().take());
    });
}

/// A texture filled before keeps its contents, and is not said to have none;
/// the update goes with a later drain, and the slots written meanwhile do not
/// wait for it.
#[test]
fn an_update_with_no_upload_memory_goes_with_a_later_drain() {
    alone(module_path!(), "an_update_with_no_upload_memory_goes_with_a_later_drain", &[], || {
        const SLOT: u64 = 0x7e57_2000;
        let source = pattern();
        let placed = Placed::inert(source.as_ptr() as u64);
        let mut memory = Vec::new();
        placed.hosted.set_sent(1);
        placed.send();
        slot_written(SLOT);
        refuse_uploads(true);
        let drained = take(2).expect("the slot");
        assert!(drained.uploads.is_empty() && drained.unfilled.is_empty());
        assert_eq!(drained.mirrors, [SLOT]);
        assert_eq!(test_pending_count(placed.address), 1, "the update is not lost");
        assert!(placed.hosted.ready() && !placed.hosted.unfilled());

        refuse_uploads(false);
        give_arena(&mut memory);
        let drained = take(3).expect("the copy");
        assert!(drained.uploads[0].copies().is_some());
        assert_eq!(test_pending_count(placed.address), 0);
        drop(drained);
        drop(QUEUE.lock().unwrap().take());
    });
}

/// An upload that waits for memory is given up once its texture has left the
/// registry, and dropped by a release as any other.
#[test]
fn an_upload_of_a_texture_that_left_does_not_wait() {
    alone(module_path!(), "an_upload_of_a_texture_that_left_does_not_wait", &[], || {
        let source = pattern();
        let address = source.as_ptr() as u64;
        for released in [false, true] {
            let placed = Placed::inert(address);
            placed.send();
            refuse_uploads(true);
            assert!(is_only(&take(1).expect("the first drain").unfilled, &placed));
            placed.hosted.drained();
            assert_eq!(test_pending_count(address), 1);
            if released {
                super::released(address as usize, BYTES);
            } else {
                placed.leave();
            }
            let drained = take(2).expect("the upload leaves the queue");
            assert!(drained.uploads.is_empty(), "a released upload is never a copy");
            assert!(drained.unfilled.is_empty(), "the texture already moved to its resting state");
            assert!(placed.hosted.unfilled() && !placed.hosted.copied_before_any_reader());
            assert_eq!(test_pending_count(address), 0);
            assert_eq!(refuse_uploads(false), 1, "no memory is asked for it again");
        }
        drop(QUEUE.lock().unwrap().take());
    });
}

/// One copy in a drain fills the texture whatever became of its other uploads
/// there; with none it is said to have no contents once; one whose memory was
/// released is only moved to its resting state if it was made.
#[test]
fn a_drain_with_several_uploads_of_a_texture_goes_by_its_copies() {
    alone(module_path!(), "a_drain_with_several_uploads_of_a_texture_goes_by_its_copies", &[], || {
        let failed = || Bytes::Read(None, 0);
        // The uploads' bytes; how many are sent, and whether it has no contents.
        type Case = ([fn() -> Bytes; 2], usize, bool);
        let cases: [Case; 5] = [
            ([failed, Placed::read], 1, false),
            ([Placed::read, failed], 1, false),
            ([Placed::read, Placed::read], 2, false),
            ([failed, failed], 0, true),
            ([|| Bytes::Dropped, || Bytes::Dropped], 0, true),
        ];
        for (n, (bytes, sent, unfilled)) in cases.into_iter().enumerate() {
            let placed = Placed::inert(0x7e57_2100_0000);
            for bytes in bytes {
                *placed.send().state() = bytes();
            }
            let drained = take(n as u64 + 1).expect("a drain");
            assert_eq!(drained.uploads.len(), sent, "case {n}");
            assert_eq!(is_only(&drained.unfilled, &placed), unfilled, "case {n}");
            assert_eq!(drained.unfilled.is_empty(), !unfilled, "case {n}");
        }
        drop(QUEUE.lock().unwrap().take());
    });
}

/// What a making of a slot does, as `HostHeap::make_from` goes by [`hold`]:
/// keeps what it shows (`Ok(None)`), shows a texture, or reads null.
fn make(slot: u64, key: u64, view: &View) -> Result<Option<Arc<Hosted>>, Miss> {
    match hold(slot, key, view, By::Drain) {
        Hold::Keep => Ok(None),
        Hold::Leave => panic!("only a making ahead leaves a slot"),
        Hold::Make(_, found) => match found.take() {
            Ok((hosted, _)) => Ok(Some(hosted)),
            Err(miss) => {
                unshown(slot);
                Err(miss)
            }
        },
    }
}

fn shows(made: &Result<Option<Arc<Hosted>>, Miss>, placed: &Placed) -> bool {
    matches!(made, Ok(Some(hosted)) if Arc::ptr_eq(hosted, &placed.hosted))
}

fn waits_null(slot: u64, key: u64, view: &View) -> bool {
    matches!(make(slot, key, view), Err(Miss::NotFilled)) && test_hold(slot) == Some(false)
}

/// Runs `f` with the submissions up to 5 finished and the holds its own, unless
/// view ages are held here, which these textures have none of.
fn with_holds(f: impl FnOnce()) {
    if view_age() {
        eprintln!("view ages are held here; skipped");
        return;
    }
    let _state = crate::host::test_retirement_state(5, 5);
    let _holds = HOLDS_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    f();
}

/// No slot shows a texture whose first copy could not be made: one that shows
/// the same texture at another residency keeps that, the others read null, and
/// all show it once a copy is sent.
#[test]
fn slots_wait_for_the_first_copy_of_a_texture_with_no_contents() {
    with_holds(|| {
        const ADDRESS: u64 = 0x7e57_2200_0000;
        let [empty, reused, own, next] = [0x7e57_2220u64, 0x7e57_2240, 0x7e57_2260, 0x7e57_2280];
        let other = Placed::inert(ADDRESS + 0x100_0000);
        other.hosted.set_sent(4);
        let old = Placed::inert(ADDRESS);
        old.hosted.set_sent(4);
        let view = view(ADDRESS);
        slot_writing(own, 1);
        assert!(shows(&make(own, 1, &view), &old));
        assert!(shows(&make(reused, 1, &self::view(other.address)), &other));

        // The control: before its drain, slots are held on what they show, but
        // for one of another texture.
        let new = Placed::inert(ADDRESS);
        slot_writing(own, 2);
        assert!(matches!(make(own, 2, &view), Ok(None)));
        assert!(matches!(make(empty, 2, &view), Ok(None)));
        assert!(shows(&make(reused, 2, &view), &new));

        new.hosted.drained();
        assert_eq!(slots_unfilled(&[(ADDRESS, new.hosted.clone())]), [reused]);
        assert!(waits_null(reused, 2, &view));
        assert!(waits_null(next, 2, &view));
        assert!(matches!(lookup(&view), Err(Miss::NotFilled)), "nor does a list's own view");
        assert!(matches!(make(own, 2, &view), Ok(None)), "kept on the residency before");
        let still = with_registry(|r| r.by_address[&ADDRESS].iter().any(|(s, h)| *s == own && Arc::ptr_eq(h, &old.hosted)));
        assert!(still);
        assert!(matches!(make(reused, 2, &view), Ok(None)), "null until then");
        assert!(due().is_empty());

        new.hosted.set_sent(5);
        assert_eq!(due(), [empty, reused, own, next]);
        for slot in [empty, reused, own, next] {
            assert!(shows(&make(slot, 2, &view), &new), "{slot:#x}");
            assert_eq!(test_hold(slot), None);
        }
        assert!(lookup(&view).is_ok());
        for slot in [empty, reused, own, next] {
            test_forget(slot);
        }
    });
}

/// A slot held on a texture until the copy of a newer one does not stay on it
/// if that texture turns out to have no contents.
#[test]
fn a_slot_is_not_held_on_a_texture_with_no_contents() {
    with_holds(|| {
        const ADDRESS: u64 = 0x7e57_2400_0000;
        const SLOT: u64 = 0x7e57_2420;
        let other = Placed::inert(ADDRESS + 0x100_0000);
        other.hosted.set_sent(4);
        let view = view(ADDRESS);
        assert!(shows(&make(SLOT, 1, &self::view(other.address)), &other));
        let first = Placed::inert(ADDRESS);
        assert!(shows(&make(SLOT, 2, &view), &first));
        let second = Placed::inert(ADDRESS);
        slot_writing(SLOT, 3);
        assert!(matches!(make(SLOT, 3, &view), Ok(None)), "held on the first");

        first.hosted.drained();
        assert_eq!(slots_unfilled(&[(ADDRESS, first.hosted.clone())]), [SLOT]);
        assert!(waits_null(SLOT, 3, &view));
        second.hosted.set_sent(5);
        assert_eq!(due(), [SLOT]);
        assert!(shows(&make(SLOT, 3, &view), &second));
        test_forget(SLOT);
    });
}

/// A release or a slot free can detach a shown texture before its first
/// upload fails. Those slots still need to go null; a filled texture keeps
/// the ordinary released/freed hold.
#[test]
fn detached_slots_do_not_keep_an_unfilled_texture() {
    with_holds(|| {
        const ADDRESS: u64 = 0x7e57_2600_0000;
        let [released_slot, freed_slot, filled_slot] = [0x7e57_2620u64, 0x7e57_2640, 0x7e57_2660];
        let other = Placed::inert(ADDRESS + 0x100_0000);
        other.hosted.set_sent(4);
        let empty = Placed::inert(ADDRESS);
        let empty_view = self::view(ADDRESS);
        let filled_view = self::view(other.address);
        for slot in [released_slot, freed_slot] {
            assert!(shows(&make(slot, 1, &filled_view), &other));
            assert!(shows(&make(slot, 2, &empty_view), &empty));
        }
        assert!(shows(&make(filled_slot, 1, &filled_view), &other));

        super::released(ADDRESS as usize, BYTES);
        slot_freed(freed_slot);
        super::released(other.address as usize, BYTES);
        assert!(freed_held(freed_slot, None, false));
        // Neither old binding remains in the address map.
        assert!(with_registry(|r| !r.by_address.contains_key(&ADDRESS)));
        empty.hosted.drained();
        let mut slots = slots_unfilled(&[(ADDRESS, empty.hosted.clone())]);
        slots.sort_unstable();
        assert_eq!(slots, [released_slot, freed_slot]);
        assert!(matches!(make(released_slot, 2, &empty_view), Err(Miss::NotFilled)));
        assert!(!freed_held(freed_slot, None, false), "the host can make the record null");
        assert!(take_freed_hold(freed_slot).is_some(), "the slot hold kept its lifetime");
        assert!(matches!(make(filled_slot, 1, &filled_view), Ok(None)), "a filled release still lingers");
        for slot in [released_slot, freed_slot, filled_slot] {
            test_forget(slot);
        }
    });
}
