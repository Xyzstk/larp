use super::*;

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

// Own the bytes until after unregister, including early returns and unwinding.
struct Registered {
    storage: Vec<u8>,
    start: usize,
}

impl Drop for Registered {
    fn drop(&mut self) {
        crate::shadow::unregister(self.start, self.start as u64);
    }
}

const SIZE: usize = 1 << 20;

fn mirrored() -> Option<(&'static Host, Registered, std::sync::Arc<crate::shadow::Shadow>)> {
    let Some(host) = host() else {
        eprintln!("skipping compare: no usable D3D12 device");
        return None;
    };
    let mut storage = vec![0u8; SIZE + 65536];
    let start = (storage.as_mut_ptr() as usize).next_multiple_of(65536);
    crate::shadow::register(start, start as u64, SIZE as u64);
    let registered = Registered { storage, start };
    let Some(shadow) = crate::shadow::found(start as u64, SIZE as u64).map(|found| found.shared()) else {
        eprintln!("skipping compare: no shadow available");
        return None;
    };
    if !shadow.carded() {
        eprintln!("skipping compare: GPU-local mirroring unavailable");
        return None;
    }
    Some((host, registered, shadow))
}

/// A live registration and a declared write with its compare twin
/// already allocated, so planning the write needs no graphics upload.
pub(super) fn prepared_write() -> Option<(impl Sized, Declared)> {
    let (host, registered, shadow) = mirrored()?;
    let start = registered.start;
    assert!(shadow.card_make_before(|size| host.uav_buffer(Pool::Copies, crate::shadow::card_hash_bytes(size))));
    Some((registered, (shadow, vec![(start, start + 64)])))
}

fn executor(host: &Host) -> impl Fn(&ID3D12GraphicsCommandList, u64) + '_ {
    // SAFETY: create a private fence and an unnamed auto-reset event on the live device.
    let fence: ID3D12Fence = unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
    // SAFETY: transfer the new event's only handle to the closure's owner.
    let event = unsafe { OwnedHandle::from_raw_handle(CreateEventW(None, false, false, None).unwrap().0) };
    move |list, value| {
        let handle = HANDLE(event.as_raw_handle());
        // SAFETY: the closure owns the event through the wait. Arm it before
        // submitting so registration cannot fail with a list in flight.
        unsafe { fence.SetEventOnCompletion(value, handle) }.unwrap();
        host.run_own(list, &fence, value, None).unwrap();
        wait_card(handle, "the mirrored compare test");
    }
}

#[test]
#[ignore = "requires a D3D12 device and GPU-local mirrored buffers"]
fn disjoint_writes_in_one_piece_land_without_widening() {
    let Some((host, registered, shadow)) = mirrored() else { return };
    let start = registered.start;
    let (upload, mapped) = host.upload_buffer(Pool::Copies, SIZE as u64).unwrap();
    let execute = executor(host);
    let clear = host.new_list().unwrap();
    // SAFETY: the mapped upload covers SIZE bytes. The list and both resources
    // live until execute waits for completion before any reuse.
    unsafe {
        std::ptr::write_bytes(mapped, 0, SIZE);
        clear
            .list
            .CopyBufferRegion(&shadow.buffer, 0, &upload, 0, SIZE as u64);
        clear.list.Close().unwrap();
    }
    execute(&clear.list, 1);
    let declarations = [(
        shadow.clone(),
        vec![(start + 64, start + 65), (start + 4096, start + 4097)],
    )];
    let plan = host
        .card_before(&[], &declarations, true)
        .expect("card comparison");
    let writes = host.new_list().unwrap();
    // SAFETY: the clear completed; every write and copy is within the mapped upload.
    unsafe {
        mapped.add(64).write(0xa1);
        mapped.add(2048).write(0xcc);
        mapped.add(4096).write(0xb2);
        writes
            .list
            .CopyBufferRegion(&shadow.buffer, 0, &upload, 0, 65536);
        writes.list.Close().unwrap();
    }
    execute(&writes.list, 2);
    execute(&plan.check.as_ref().unwrap().cast().unwrap(), 3);
    host.relay_card_back(&[&plan], &mut None);
    host.card_done(plan);
    let storage = &registered.storage;
    let offset = start - storage.as_ptr() as usize;
    let title = &storage[offset..offset + SIZE];
    assert_eq!((title[64], title[4096]), (0xa1, 0xb2));
    assert_eq!(title[2048], 0, "undeclared GPU write must not land");
    assert_eq!(title.iter().filter(|&&byte| byte != 0).count(), 2);
}

#[test]
#[ignore = "requires a D3D12 device and GPU-local mirrored buffers"]
fn profile_disjoint_compare_cost() {
    let Some((host, registered, shadow)) = mirrored() else { return };
    let start = registered.start;
    let (upload, mapped) = host.upload_buffer(Pool::Copies, SIZE as u64).unwrap();
    let execute = executor(host);
    let clear = host.new_list().unwrap();
    // SAFETY: the mapped upload covers SIZE bytes. The list and both resources
    // live until execute waits for completion before any reuse.
    unsafe {
        std::ptr::write_bytes(mapped, 0, SIZE);
        clear
            .list
            .CopyBufferRegion(&shadow.buffer, 0, &upload, 0, SIZE as u64);
        clear.list.Close().unwrap();
    }
    execute(&clear.list, 1);

    let mut value = 1;

    for stride in [65536, 256] {
        let ranges: Vec<_> = (0..SIZE)
            .step_by(stride)
            .map(|offset| (start + offset, start + offset + 1))
            .collect();
        let declarations = [(shadow.clone(), ranges)];
        let mut times = Vec::new();
        for round in 0..11 {
            let began = std::time::Instant::now();
            let count = CARD_PASSES[2].load(Ordering::Relaxed);
            let plan = host.card_before(&[], &declarations, true).unwrap();
            let dispatches = CARD_PASSES[2].load(Ordering::Relaxed) - count;
            value += 1;
            execute(&plan.check.as_ref().unwrap().cast().unwrap(), value);
            host.relay_card_back(&[&plan], &mut None);
            host.card_done(plan);
            if round > 1 {
                times.push((began.elapsed().as_micros(), dispatches));
            }
        }
        times.sort_unstable();
        eprintln!(
            "COMPARE ranges={} gpu_dispatches={} median_us={} trials={times:?}",
            declarations[0].1.len(),
            times[times.len() / 2].1, times[times.len() / 2].0
        );
    }
}

/// A flight with nothing but its card plan.
fn flight_with(card: Option<CardPlan>) -> Late {
    Late::Run(Flight {
        readback: None,
        number: 0,
        queue: crate::queues::GRAPHICS,
        fence: 0,
        sends_fence: 0,
        copies: 0,
        feed_summary: None,
        lists: Vec::new(),
        order: Vec::new(),
        card,
        back: Vec::new(),
        closed: Vec::new(),
        backs: Vec::new(),
        touch: None,
        layers: Vec::new(),
        sent_at: Default::default(),
    })
}

/// A plan whose results have the number `results` (0: it compares nothing).
fn plan_with(results: u64) -> CardPlan {
    CardPlan {
        ranges: Vec::new(),
        check: None,
        _synced: Vec::new(),
        lists: Vec::new(),
        results,
        sent_as: 0,
        inflight: false,
        inflight_landed: 0,
    }
}

#[test]
fn results_are_back_once_the_plans_up_to_the_oldest_wanted_have_landed() {
    let mut line = Line::new();
    line.line.extend([1, 0, 2, 3].map(|results| flight_with(Some(plan_with(results)))));
    assert!(!line.results_are_back(1));
    // The relay has the first in hand: its results are being read.
    line.line.remove(0);
    line.settling = true;
    assert!(!line.results_are_back(1));
    // It is done, and at once the relay has the next one in hand.
    line.line.remove(0);
    line.results_landed = 1;
    assert!(line.results_are_back(1), "the landing of a later flight is not waited for");
    assert!(!line.results_are_back(2));
    line.settling = false;
    assert!(line.results_are_back(1), "nor one in the air");
    assert!(!line.results_are_back(3));
    // Plans that are not in the air (made for a submission that is waited
    // for) and flights without results are nothing to wait for here.
    let mut line = Line::new();
    line.line.extend([flight_with(None), flight_with(Some(plan_with(0))), flight_with(Some(plan_with(9)))]);
    assert!(line.results_are_back(8));
    assert!(!line.results_are_back(9));
}

/// Leaves room for the results of `dwords` pieces only, 16 of them for a
/// copy of [`SIZE`]. Alone in the process.
fn small_results(dwords: u32) {
    let mut work = CARD_WORK.lock().unwrap();
    work.as_mut().expect("copies in the card's memory").results =
        card_results::Results::new(dwords, (SIZE / 65536) as u32);
}

fn results_taken() -> u32 {
    CARD_WORK.lock().unwrap().as_ref().unwrap().results.taken()
}

#[test]
fn a_landing_gives_the_results_back_and_says_up_to_which_plan() {
    alone_in_process::alone(module_path!(), "a_landing_gives_the_results_back_and_says_up_to_which_plan", &[("LARP_GPU_TIMING", "0")], || {
        let Some((host, registered, shadow)) = mirrored() else { return };
        small_results(40);
        let declarations = [(shadow.clone(), vec![(registered.start, registered.start + SIZE)])];
        let plan = || host.card_before(&[], &declarations, true).expect("a plan");
        let plans = [plan(), plan()];
        // Behind the lists the plans sent, which are waited for with it.
        Ahead::clear(host, &registered, shadow.clone());
        assert_eq!((plans[0].results, plans[1].results, results_taken()), (1, 2, 32));
        assert_eq!(host.card_results_short(), Some(1));
        // Eight dwords are left. A plan that did not wait takes none that
        // are in use: all its pieces are fetched, compared or not.
        let third = plan();
        assert!(!third.ranges.is_empty() && third.ranges.iter().all(|range| !range.compared));
        assert_eq!((third.results, results_taken()), (0, 32));
        host.card_done(third);
        assert_eq!(results_taken(), 32);
        let [first, second] = plans;
        line().settling = true;
        host.relay_land(vec![flight_with(Some(first))], &mut None);
        assert_eq!((line().results_landed, results_taken(), host.card_results_short()), (1, 16, None));
        line().settling = true;
        host.relay_land(vec![flight_with(Some(second)), flight_with(None)], &mut None);
        assert_eq!((line().results_landed, results_taken()), (2, 0));
        line().settling = true;
        host.relay_land(vec![flight_with(None)], &mut None);
        assert_eq!(line().results_landed, 2);
    });
}

/// With a plan always in the air: what each one's compare flagged is read
/// after the next one's compare has run.
#[test]
fn pieces_land_from_every_place_of_the_results() {
    alone_in_process::alone(module_path!(), "pieces_land_from_every_place_of_the_results", &[("LARP_GPU_TIMING", "0")], || {
        let Some((host, registered, shadow)) = mirrored() else { return };
        small_results(56);
        let ahead = Ahead::clear(host, &registered, shadow.clone());
        let execute = executor(host);
        let declarations = [(shadow, vec![(registered.start, registered.start + SIZE)])];
        let mut places = Vec::new();
        let mut air: Option<CardPlan> = None;
        let land = |plan: CardPlan| {
            host.relay_card_back(&[&plan], &mut None);
            host.card_done(plan);
        };
        for piece in 0..12 {
            let plan = host.card_before(&[], &declarations, true).expect("a plan");
            assert!(plan.ranges.iter().all(|range| range.compared));
            places.push(plan.ranges[0].at);
            let writes = ahead.list(piece);
            execute(&writes.host().list, 2 * piece as u64 + 1);
            execute(&plan.check.as_ref().unwrap().cast().unwrap(), 2 * piece as u64 + 2);
            if let Some(before) = air.replace(plan) {
                land(before);
            }
        }
        if let Some(last) = air {
            land(last);
        }
        assert_eq!(places[..6], [0, 16, 32, 0, 16, 32]);
        ahead.landed(&registered, 12);
    });
}

/// Sends lists to the card as the title's go there, each a write into a
/// piece of a copy in the card's memory.
#[derive(Clone)]
struct Ahead {
    host: &'static Host,
    start: usize,
    shadow: std::sync::Arc<crate::shadow::Shadow>,
    upload: ID3D12Resource,
    mapped: usize,
}

// SAFETY: D3D12 objects are free-threaded; each byte of the mapping is
// written by one list's making.
unsafe impl Send for Ahead {}

impl Ahead {
    /// The copy's card side is cleared first, as title memory is.
    fn clear(host: &'static Host, registered: &Registered, shadow: std::sync::Arc<crate::shadow::Shadow>) -> Self {
        let (upload, mapped) = host.upload_buffer(Pool::Copies, SIZE as u64).unwrap();
        let clear = host.new_list().unwrap();
        // SAFETY: the mapped upload covers SIZE bytes; the list and both
        // resources live until its run was waited for.
        unsafe {
            std::ptr::write_bytes(mapped, 0, SIZE);
            clear.list.CopyBufferRegion(&shadow.buffer, 0, &upload, 0, SIZE as u64);
            clear.list.Close().unwrap();
        }
        executor(host)(&clear.list, 1);
        Self { host, start: registered.start, shadow, upload, mapped: mapped as usize }
    }

    /// Writes `piece + 1` at byte `piece` of piece `piece`.
    fn list(&self, piece: usize) -> crate::list::Detached {
        let list = self.host.new_list().unwrap();
        let from = (piece * 65536) as u64;
        // SAFETY: inside the mapping and both buffers; no list before this
        // one reads the piece.
        unsafe {
            ((self.mapped + piece * 65536 + piece) as *mut u8).write(piece as u8 + 1);
            list.list.CopyBufferRegion(&self.shadow.buffer, from, &self.upload, from, 65536);
            list.list.ResourceBarrier(&[transition(
                &self.shadow.buffer,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COMMON,
            )]);
        }
        list.defer_gpu_write(&self.shadow, self.start, SIZE);
        list.close();
        crate::list::Detached::for_test(list)
    }

    fn send(&self, piece: usize) {
        let mut evicted = RecycledBindBuffers::default();
        self.host.execute_late(vec![self.list(piece)], vec![0], crate::queues::GRAPHICS, [0; 2], &mut evicted);
    }

    /// Title memory holds what the first `pieces` lists wrote, and nothing
    /// else.
    fn landed(&self, registered: &Registered, pieces: usize) {
        let offset = self.start - registered.storage.as_ptr() as usize;
        let title = &registered.storage[offset..offset + SIZE];
        let found: Vec<(usize, u8)> = title.iter().copied().enumerate().filter(|&(_, byte)| byte != 0).collect();
        let wanted: Vec<(usize, u8)> = (0..pieces).map(|piece| (piece * 65536 + piece, piece as u8 + 1)).collect();
        assert_eq!(found, wanted);
    }
}

/// The graphics queue stops at the values it is told to wait for; what is
/// still behind them goes on when this is dropped.
struct Gate(ID3D12Fence);

impl Gate {
    fn new(host: &Host) -> Self {
        // SAFETY: a plain fence.
        Self(unsafe { host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap())
    }

    fn before(&self, host: &Host, value: u64) {
        // SAFETY: the fence outlives the wait, whose value `drop` reaches.
        host.with_queue(crate::queues::GRAPHICS, |queue| unsafe { queue.Wait(&self.0, value) }).unwrap();
    }

    fn open(&self, value: u64) {
        // SAFETY: a fence of the test's own.
        unsafe { self.0.Signal(value) }.unwrap();
    }
}

impl Drop for Gate {
    fn drop(&mut self) {
        // SAFETY: as in `open`.
        let _ = unsafe { self.0.Signal(1 << 32) };
    }
}

fn waits_for_results() -> u64 {
    LATE_STATS[WHY_RESULTS].load(Ordering::Relaxed)
}

/// Whether `is` came true within 20 seconds.
fn in_time(is: impl Fn() -> bool) -> bool {
    let began = std::time::Instant::now();
    while !is() {
        if began.elapsed().as_secs() >= 20 {
            return false;
        }
        std::thread::yield_now();
    }
    true
}

#[test]
fn a_full_area_waits_for_the_oldest_flight_and_leaves_the_card_its_work() {
    alone_in_process::alone(
        module_path!(),
        "a_full_area_waits_for_the_oldest_flight_and_leaves_the_card_its_work",
        &[("LARP_GPU_TIMING", "0")],
        || {
            let Some((host, registered, shadow)) = mirrored() else { return };
            small_results(40);
            let ahead = Ahead::clear(host, &registered, shadow);
            let gate = Gate::new(host);
            let compared = CARD_PASSES[2].load(Ordering::Relaxed);
            // Each on a thread of its own: one that waits where it should not
            // is a failure then, and not a test that never ends.
            let send = |piece| {
                let ahead = ahead.clone();
                let (told, sent) = std::sync::mpsc::channel();
                let thread = std::thread::spawn(move || {
                    ahead.send(piece);
                    let _ = told.send(());
                });
                (thread, sent)
            };
            let in_20_s = std::time::Duration::from_secs(20);
            let mut two_went = true;
            for piece in 0..2 {
                gate.before(host, piece as u64 + 1);
                let (thread, sent) = send(piece);
                if sent.recv_timeout(in_20_s).is_err() {
                    two_went = false;
                    gate.open(2);
                }
                thread.join().unwrap();
            }
            let after_two = (waits_for_results(), results_taken());
            let (third, sent) = send(2);
            let waited = in_time(|| waits_for_results() == 1);
            let free = try_lock_submitted(&host.submitted).is_some();
            gate.open(1);
            let went = sent.recv_timeout(in_20_s).is_ok();
            let flying = line().line.iter().filter(|item| matches!(item, Late::Run(f) if f.card.is_some())).count();
            // Before any check: nothing may stay behind the gate.
            gate.open(2);
            third.join().unwrap();
            settle_now(WHY_SYNC);
            assert!(two_went, "a submission waited though the largest plan has room");
            assert_eq!(after_two, (0, 32), "two plans of 16 have room in 40");
            assert!(waited, "the third submission found room where there is none");
            assert!(free, "the submission lock was held during the wait");
            assert!(went, "the third submission waited for the second flight too");
            assert_eq!(flying, 2, "the second and the third are the card's work");
            assert_eq!(CARD_PASSES[2].load(Ordering::Relaxed) - compared, 3);
            ahead.landed(&registered, 3);
            assert_eq!(results_taken(), 0);
        },
    );
}

#[test]
fn submissions_sent_under_one_lock_look_for_room_each() {
    alone_in_process::alone(
        module_path!(),
        "submissions_sent_under_one_lock_look_for_room_each",
        &[("LARP_GPU_TIMING", "0")],
        || {
            let Some((host, registered, shadow)) = mirrored() else { return };
            small_results(40);
            let ahead = Ahead::clear(host, &registered, shadow);
            let gate = Gate::new(host);
            let compared = CARD_PASSES[2].load(Ordering::Relaxed);
            gate.before(host, 1);
            let opener = {
                let gate = Gate(gate.0.clone());
                std::thread::spawn(move || {
                    // (Dropped at the end: the gate is open then.)
                    let _gate = gate;
                    in_time(|| waits_for_results() == 1)
                })
            };
            let mut evicted = RecycledBindBuffers::default();
            host.send_late(crate::queues::GRAPHICS, &mut evicted, |submitted, evicted| {
                let mut all = LateSend::default();
                for piece in 0..3 {
                    let lists = vec![ahead.list(piece)];
                    all.lists += host
                        .execute_late_locked(submitted, evicted, lists, vec![0], crate::queues::GRAPHICS, [0; 2])
                        .lists;
                }
                all
            });
            let waited = opener.join().unwrap();
            settle_now(WHY_SYNC);
            assert!(waited, "the third submission found room where there is none");
            assert_eq!(CARD_PASSES[2].load(Ordering::Relaxed) - compared, 3);
            ahead.landed(&registered, 3);
        },
    );
}
