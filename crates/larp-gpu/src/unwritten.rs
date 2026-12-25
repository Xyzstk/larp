//! Whether the numbers of an indirect call can be trusted.
//!
//! The title's compute programs write how much an indirect call runs, and the call runs in
//! place, as the title made it (`crate::draw` `State::execute_indirect`). A dispatch that is left
//! out because its program is not there writes nothing: the graphics driver refused the program,
//! or it was not made within the wait a frame allows. What the call reads then is what the memory
//! held before, which can be four billion groups or vertices: the card does not come back from
//! that, and Windows resets it.
//!
//! So calls are bounded on the card (`crate::indirect` `bound_call`) while a dispatch waits for
//! its program and for [`KEPT`] frames after one was left out: numbers written in one frame are
//! read in the next ones too, and a list recorded beside the one with the dispatch may run after
//! it. A senseless number runs nothing then, any other runs as it is. With no program missing a
//! call reads two words here and runs as the title made it. After the coroq fork
//! (GPL-3.0-or-later), whose contributors found the case.
//!
//! shortcut: a dispatch left out for another reason (a view that could not be bound) does not
//! count, nor does the first dispatch of a program refused long before for a list recorded
//! earlier in the same frame; count them once a log shows a lost device there.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};

/// The off switch.
const SETTING: &str = "LARP_INDIRECT_MISSING_GUARD";

/// Frames after a dispatch went without its program in which calls are bounded.
pub(crate) const KEPT: u64 = 60;

/// What an indirect call may do with its numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Numbers {
    /// Run them: every program that writes some was there.
    Written,
    /// Bound them, and run them as they are where that cannot be done: a dispatch waits for its
    /// program.
    Waited,
    /// Bound them, and leave the call out where that cannot be done: a dispatch went without its
    /// program.
    Missing,
}

/// The dispatches that wait and the frame the last left out one counts to.
struct Watch {
    waiting: AtomicU32,
    until: AtomicU64,
}

static WATCH: Watch = Watch::new();

impl Watch {
    const fn new() -> Self {
        Watch { waiting: AtomicU32::new(0), until: AtomicU64::new(0) }
    }

    fn left_out(&self, frame: u64) {
        self.until.fetch_max(frame.saturating_add(KEPT + 1), Relaxed);
    }

    /// `frame` is asked for only once a dispatch was left out.
    #[inline]
    fn numbers(&self, frame: impl FnOnce() -> u64) -> Numbers {
        let until = self.until.load(Relaxed);
        if until != 0 && frame() < until {
            Numbers::Missing
        } else if self.waiting.load(Relaxed) != 0 {
            Numbers::Waited
        } else {
            Numbers::Written
        }
    }

    fn wait(&self) -> Waiting<'_> {
        self.waiting.fetch_add(1, Relaxed);
        Waiting(self)
    }
}

/// A dispatch waits for its program as long as this lives.
pub(crate) struct Waiting<'a>(&'a Watch);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.waiting.fetch_sub(1, Relaxed);
    }
}

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| larp_core::switch::asked(SETTING).unwrap_or(true))
}

/// What the indirect call recorded now may do with its numbers.
#[inline]
pub(crate) fn numbers() -> Numbers {
    WATCH.numbers(crate::frame::current)
}

/// A dispatch waits for its program until what this returns is dropped.
pub(crate) fn waits() -> Option<Waiting<'static>> {
    on().then(|| WATCH.wait())
}

/// A dispatch of `program` was left out: it is not there.
#[cold]
pub(crate) fn left_out(program: impl std::fmt::Display) {
    if !on() {
        return;
    }
    let frame = crate::frame::current();
    WATCH.left_out(frame);
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::warn!(
            %program,
            frame,
            "indirect calls: a dispatch went without its program; what it writes is old memory, so the numbers of \
             indirect calls are bounded for {KEPT} frames after each such dispatch (said once; {SETTING}=0: not)"
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dispatch_left_out_is_remembered_for_the_frames_after_it() {
        let watch = Watch::new();
        assert_eq!(watch.numbers(|| panic!("no frame is asked for while nothing is missing")), Numbers::Written);
        watch.left_out(100);
        for (frame, expected) in [(100, Numbers::Missing), (160, Numbers::Missing), (161, Numbers::Written)] {
            assert_eq!(watch.numbers(|| frame), expected, "frame {frame}");
        }
        // A thread that is a frame behind does not shorten it, a later one makes it longer.
        watch.left_out(99);
        assert_eq!(watch.numbers(|| 160), Numbers::Missing);
        watch.left_out(130);
        assert_eq!((watch.numbers(|| 190), watch.numbers(|| 191)), (Numbers::Missing, Numbers::Written));
    }

    #[test]
    fn a_wait_counts_until_it_ends_and_less_than_a_dispatch_left_out() {
        let watch = Watch::new();
        let (first, second) = (watch.wait(), watch.wait());
        drop(first);
        assert_eq!(watch.numbers(|| 5), Numbers::Waited);
        watch.left_out(5);
        assert_eq!(watch.numbers(|| 5), Numbers::Missing);
        assert_eq!(watch.numbers(|| 5 + KEPT + 1), Numbers::Waited);
        drop(second);
        assert_eq!(watch.numbers(|| 5 + KEPT + 1), Numbers::Written);
    }

    /// The first frame of a run is number 0 too.
    #[test]
    fn a_dispatch_left_out_in_the_first_frame_counts() {
        let watch = Watch::new();
        watch.left_out(0);
        assert_eq!(watch.numbers(|| 0), Numbers::Missing);
    }

    /// Runs `check` in a process of its own (what is counted here is the whole process's) with
    /// the switch at `value`.
    fn alone(name: &str, value: &str, check: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
        crate::host::alone_in_process::alone(module_path!(), name, &[(SETTING, value)], || {
            let (list, _log) = crate::host::pix_test_support::mock_host_list();
            check(&list, &mut crate::draw::State::default());
        });
    }

    #[test]
    fn a_dispatch_without_its_program_is_counted() {
        alone("a_dispatch_without_its_program_is_counted", "", |list, state| {
            // No program set: the title asked for nothing.
            state.dispatch(list, 1, 1, 1, false);
            assert_eq!(numbers(), Numbers::Written);
            // A program that stores into textures only leaves no number out.
            let mut pictures = crate::pipeline::test_refused_pipeline("00000000000a11ce", false);
            state.set_pipeline((&raw mut *pictures).cast());
            state.dispatch(list, 1, 1, 1, false);
            assert_eq!(numbers(), Numbers::Written);
            let mut buffers = crate::pipeline::test_refused_pipeline("00000000000b0b00", true);
            state.set_pipeline((&raw mut *buffers).cast());
            state.dispatch(list, 1, 1, 1, false);
            assert_eq!(numbers(), Numbers::Missing);
        });
    }

    #[test]
    fn an_indirect_dispatch_without_its_program_is_counted_and_a_draw_is_not() {
        alone("an_indirect_dispatch_without_its_program_is_counted_and_a_draw_is_not", "", |list, state| {
            let mut refused = crate::pipeline::test_refused_pipeline("00000000000b0b01", true);
            state.set_pipeline((&raw mut *refused).cast());
            assert!(state.execute_indirect(list, (0, 16, 1), 0, None) == crate::draw::Prepare::Dropped);
            assert_eq!(numbers(), Numbers::Written);
            assert!(state.execute_indirect(list, (2, 12, 1), 0, None) == crate::draw::Prepare::Dropped);
            assert_eq!(numbers(), Numbers::Missing);
        });
    }

    #[test]
    fn the_switch_turns_it_off() {
        alone("the_switch_turns_it_off", "0", |list, state| {
            let mut refused = crate::pipeline::test_refused_pipeline("00000000000b0b02", true);
            state.set_pipeline((&raw mut *refused).cast());
            state.dispatch(list, 1, 1, 1, false);
            assert!(waits().is_none());
            assert_eq!(numbers(), Numbers::Written);
        });
    }

    /// The number of groups a dispatch of the title's really ran, by the card's own count of
    /// shader threads: a record as written, then the same record with a program missing. The
    /// senseless one is 2,097,152 groups of one thread, which a card runs in a moment: more than
    /// the bound lets through, and no danger for the card if nothing bounds it.
    #[test]
    #[ignore = "requires a D3D12 device"]
    fn a_senseless_number_runs_nothing_on_the_card_while_a_program_is_missing() {
        crate::host::alone_in_process::alone(
            module_path!(),
            "a_senseless_number_runs_nothing_on_the_card_while_a_program_is_missing",
            &[(SETTING, "")],
            groups_on_the_card,
        );
    }

    fn groups_on_the_card() {
        use crate::hostmem::Pool;
        use windows::Win32::Graphics::Direct3D12::*;

        const ONE_THREAD: &str = "[numthreads(1, 1, 1)] void main() {}";
        const BYTES: usize = 64 * 1024;

        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no host GPU here");
            return;
        };
        let root = crate::host::root_signature_from_params(&host.device, &[]).unwrap();
        let pso = crate::indirect::compile_pipeline(&host.device, &root, ONE_THREAD).unwrap();
        let mut program = crate::pipeline::test_ready_pipeline_on(true, "00000000000c0de0", 0, false, (pso, root));

        // The title's own buffer: a record of 3 groups, and at 16 the senseless one.
        let memory: &'static mut [u32] = Box::leak(vec![0u32; 2 * BYTES / 4].into_boxed_slice());
        let skip = memory.as_ptr().align_offset(BYTES);
        memory[skip..][..7].copy_from_slice(&[3, 1, 1, 0, 1024, 1024, 2]);
        let sensible = memory[skip..].as_ptr() as u64;
        let senseless = sensible + 16;
        crate::shadow::register(1, sensible, BYTES as u64);

        let mut threads = |record: u64| {
            let list = host.new_list().unwrap();
            let back = host.read_back_buffer(Pool::ReadBack, 256).unwrap();
            let mut heap: Option<ID3D12QueryHeap> = None;
            // SAFETY: plain creation and an open list; every object lives past the execution,
            // which is waited for.
            unsafe {
                host.device
                    .CreateQueryHeap(
                        &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS, Count: 1, NodeMask: 0 },
                        &mut heap,
                    )
                    .unwrap();
                let heap = heap.as_ref().unwrap();
                let mut state = Box::<crate::draw::State>::default();
                state.set_pipeline((&raw mut *program).cast());
                list.list.BeginQuery(heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, 0);
                assert!(state.execute_indirect(&list, (2, 12, 1), record, None) == crate::draw::Prepare::Ready);
                list.list.EndQuery(heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, 0);
                list.list.ResolveQueryData(heap, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, 0, 1, &back, 0);
            }
            list.close();
            host.execute(&[&list]);
            list.release();
            // SAFETY: the resolve has run; the statistics lie at the buffer's start.
            unsafe {
                let mut mapped = std::ptr::null_mut();
                back.Map(0, None, Some(&mut mapped)).unwrap();
                let read = mapped.cast::<D3D12_QUERY_DATA_PIPELINE_STATISTICS>().read_unaligned();
                back.Unmap(0, None);
                read.CSInvocations
            }
        };

        assert_eq!(numbers(), Numbers::Written);
        assert_eq!(threads(sensible), 3);
        assert_eq!(threads(senseless), 2_097_152, "as the title made it");
        left_out("a program");
        assert_eq!(numbers(), Numbers::Missing);
        // (The clamp runs one thread of its own.)
        assert_eq!(threads(sensible), 3 + 1, "a number that makes sense runs as it is");
        assert_eq!(threads(senseless), 1, "a senseless number runs nothing");
    }

    /// The records of a counted call of indexed draws lie on the card as the title wrote them,
    /// the unfilled one without vertices.
    #[test]
    #[ignore = "requires a D3D12 device"]
    fn the_records_of_draws_are_bounded_on_the_card() {
        use crate::hostmem::Pool;

        let Some(host) = crate::host::host() else {
            eprintln!("skipped: no host GPU here");
            return;
        };
        // The count of 2 before the records; the third would be bounded away as well.
        let given: [u32; 17] = [
            0, 2, //
            300, 4, 5, 6, 7, //
            u32::MAX, u32::MAX, 8, 9, 10, //
            u32::MAX, u32::MAX, 0, 0, 0,
        ];
        let (records, data) = host.upload_buffer(Pool::Upload, size_of_val(&given) as u64).unwrap();
        // SAFETY: the mapped upload buffer holds all the words.
        unsafe { data.cast::<[u32; 17]>().write_unaligned(given) };
        let list = host.new_list().unwrap();
        let (bounded, at) =
            crate::indirect::bound_call(&list, (1, 20, 3), (&records, 8), Some((&records, 4))).expect("bounded");
        list.close();
        host.execute(&[&list]);
        let back = host.read_back_buffer(Pool::ReadBack, 60).unwrap();
        let copy = host.new_list().unwrap();
        // SAFETY: the source is idle in the common state, and both buffers hold the range.
        unsafe { copy.list.CopyBufferRegion(&back, 0, &bounded, at, 60) };
        copy.close();
        host.execute(&[&copy]);
        // SAFETY: the copy has run and filled the two records read here.
        let read = unsafe {
            let mut mapped = std::ptr::null_mut();
            back.Map(0, None, Some(&mut mapped)).unwrap();
            let read = mapped.cast::<[[u32; 5]; 2]>().read_unaligned();
            back.Unmap(0, None);
            read
        };
        list.release();
        copy.release();
        assert_eq!(read, [[300, 4, 5, 6, 7], [0, 0, 8, 9, 10]]);
        // A layout the clamp cannot read is refused, never run half bounded.
        assert!(crate::indirect::bound_call(&host.new_list().unwrap(), (1, 16, 1), (&records, 8), None).is_none());
    }
}
