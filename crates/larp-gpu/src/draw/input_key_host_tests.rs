// Included in stale_taken_slot_tests, whose isolated() helper gives these
// process-wide registry/diagnostic fixtures a private child. No command list
// is submitted. The backing bytes belong to this test, not to a title.

use super::{IndexView, State, VertexView};

#[cfg(feature = "diagnostics")]
fn input_host_counts() -> [u64; 2] {
    use std::sync::atomic::Ordering;
    std::array::from_fn(|i| super::INPUT_RECORD_CALLS[i].load(Ordering::Relaxed))
}

#[cfg(feature = "diagnostics")]
fn input_host_delta(before: [u64; 2]) -> [u64; 2] {
    let after = input_host_counts();
    std::array::from_fn(|i| after[i] - before[i])
}

fn input_host_warm(state: &mut State, list: &crate::host::HostList, mask: u32) {
    // First publication of a host copy can advance the registry sequence.
    // Wait for that bounded setup, never fabricate a reusable key.
    for _ in 0..4 {
        assert!(state.input_buffers(list, mask, true));
        let at = (list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current());
        if state.input_vertex == Some((at.0, at.1, at.2, mask))
            && state.input_index == Some((at.0, at.1, at.2, 0))
        {
            return;
        }
    }
    panic!("input fixture did not stabilize after making its copies");
}

#[test]
#[ignore = "requires a D3D12 hardware device and isolated buffer registry"]
#[cfg(feature = "diagnostics")]
fn input_recordings_keep_live_copy_uses_and_rebind() {
    if !isolated("input_recordings_keep_live_copy_uses_and_rebind") {
        return;
    }
    let Some(device) = hardware() else {
        eprintln!("SKIPPED: no compatible D3D12 hardware for input recording");
        return;
    };
    let bytes = Box::new([0u32; 1024]);
    let at = bytes.as_ptr() as usize;
    let _guard = crate::bufobj::TestUploaded::register(at, 4096);
    let object = crate::bufobj::at(at).expect("test object");
    crate::shadow::register_object(object.clone());
    let address = at as u64;
    let view = VertexView { address, size: 64, stride: 16 };
    let index = IndexView { address: address + 1024, size: 64, format: 57 }; // R16_UINT
    let list = device.new_list().expect("open list");
    let mut state = State::default();
    state.set_vertex_buffers(0, &[view]);
    state.set_index_buffer(Some(&index));
    input_host_warm(&mut state, &list, 1);
    let vertex_copy = state.input_copies.iter().find(|c| !c.0).unwrap().1.clone();
    let index_copy = state.input_copies.iter().find(|c| c.0).unwrap().1.clone();
    assert!(vertex_copy.uploaded());
    assert!(Arc::ptr_eq(&vertex_copy, &index_copy));
    // Uploaded copies are layer-owned; refresh holds them rather than
    // inserting a deferred CPU-mirror refresh range.
    assert!(vertex_copy.only_held());
    assert!(list.holds_copy(&vertex_copy));
    assert!(vertex_copy.refresh_asked(&list, address, 64));
    assert!(!list.refresh_asked(&vertex_copy, address as usize, 64));
    let before = input_host_counts();
    state.set_vertex_buffers(0, &[view]);
    state.set_index_buffer(Some(&index));
    // A write lock opened AFTER the first recording must still be noticed
    // while standing. Do not submit a draw or emulate an upload.
    crate::bufobj::lock_opened(&object);
    assert!(state.input_buffers(&list, 1, true));
    assert!(crate::bufobj::lock_closing(&object));
    assert_eq!(input_host_delta(before), [0, 0]);
    let uses = list.take_open_uses();
    assert_eq!(uses.len(), 1);
    assert!(Arc::ptr_eq(&uses[0], &object));
    assert!(Arc::ptr_eq(&state.input_copies.iter().find(|c| !c.0).unwrap().1, &vertex_copy));
    assert!(Arc::ptr_eq(&state.input_copies.iter().find(|c| c.0).unwrap().1, &index_copy));

    // An inactive title descriptor is retained but its GPU binding is not
    // made until the layout requests the slot.
    let before = input_host_counts();
    state.set_vertex_buffers(1, &[VertexView { address: address + 128, ..view }]);
    assert!(state.input_buffers(&list, 1, true));
    assert_eq!(input_host_delta(before), [0, 0]);
    assert!(state.input_buffers(&list, 3, true));
    assert_eq!(input_host_delta(before), [1, 0]);
    assert!(state.input_copies.iter().any(|c| !c.0 && c.2 == address + 128));
    let before = input_host_counts();
    state.clear_vertex_buffers(1, 1);
    assert!(state.input_buffers(&list, 3, true));
    assert_eq!(input_host_delta(before), [1, 0]);

    // Registry change invalidates both otherwise-identical keys.
    let before = input_host_counts();
    crate::descriptor::stage::changed(address, address + 64);
    assert!(state.input_buffers(&list, 3, true));
    assert_eq!(input_host_delta(before), [1, 1]);
    // Missing index backing is a documented null-page refusal, not an
    // arbitrary invalid pointer: no host index call, no reusable index key.
    let before = input_host_counts();
    state.set_index_buffer(Some(&IndexView { address: 2, ..index }));
    assert!(!state.input_buffers(&list, 3, true));
    assert!(state.input_index.is_none());
    assert!(!state.input_buffers(&list, 3, true));
    assert_eq!(input_host_delta(before), [0, 0]);
    state.set_index_buffer(Some(&index));
    input_host_warm(&mut state, &list, 3);

    // Reusing the State on another list must re-record; old list ownership
    // remains until the old list is closed and released.
    let next = device.new_list().expect("next open list");
    assert_ne!(list.refresh_key(), next.refresh_key());
    assert!(!next.holds_copy(&vertex_copy));
    assert!(!vertex_copy.refresh_asked(&next, address, 64));
    let before = input_host_counts();
    assert!(state.input_buffers(&next, 3, true));
    assert_eq!(input_host_delta(before), [1, 1]);
    assert!(next.holds_copy(&vertex_copy));
    assert!(vertex_copy.refresh_asked(&next, address, 64));
    assert!(!next.refresh_asked(&vertex_copy, address as usize, 64));
    assert!(list.holds_copy(&vertex_copy));

    // A positive partial backing size is still legal and an empty index
    // backing is not. Use the actual host copy's boundary without asking
    // the registry to resolve a deliberately out-of-range title view.
    let tail = address + 4096 - 32;
    assert_eq!(vertex_copy.left(tail), 32);
    assert_eq!(super::backed_view_size(64, vertex_copy.left(tail)), 32);
    assert_eq!(super::index_view_size(64, vertex_copy.left(tail)), Some(32));
    assert_eq!(super::index_view_size(64, vertex_copy.left(address + 4096)), None);

    drop(state);
    next.close();
    next.release();
    list.close();
    list.release();
    crate::shadow::let_go_object(&object);
}

#[test]
#[ignore = "requires a D3D12 hardware device and isolated buffer registry"]
#[cfg(feature = "diagnostics")]
fn input_recordings_rebind_clipped_window() {
    if !isolated("input_recordings_rebind_clipped_window") {
        return;
    }
    let Some(device) = hardware() else {
        eprintln!("SKIPPED: no compatible D3D12 hardware for clipped input window");
        return;
    };
    // Own a full aligned window within this allocation. No arbitrary title
    // addresses are mapped or read, and no list is submitted.
    const WINDOW: usize = 4 << 20;
    let bytes = vec![0u8; WINDOW * 2];
    let base = (bytes.as_ptr() as usize).next_multiple_of(WINDOW);
    assert!(base + WINDOW <= bytes.as_ptr() as usize + bytes.len());
    let adjacent = base + 0x40000;
    let address = (adjacent - 64) as u64;
    let view = VertexView { address, size: 32, stride: 16 };
    let list = device.new_list().expect("open list");
    let mut state = State::default();
    state.set_vertex_buffers(0, &[view]);
    let stabilize = |state: &mut State| {
        for _ in 0..4 {
            assert!(state.input_buffers(&list, 1, false));
            if state.input_vertex == Some((list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current(), 1)) {
                return;
            }
        }
        panic!("window recording did not stabilize");
    };
    stabilize(&mut state);
    let original = state.input_copies[0].1.clone();
    assert!(original.window());
    assert!(original.left(address) > 64);
    let before = input_host_counts();
    state.set_vertex_buffers(0, &[view]);
    assert!(state.input_buffers(&list, 1, false));
    assert_eq!(input_host_delta(before), [0, 0]);

    // Same title view, a neighboring ownership change cuts the loose
    // window. The existing registry generation must force an actual bind.
    crate::shadow::register_taken_for_test(1, adjacent as u64, 0x10000);
    let before = input_host_counts();
    state.set_vertex_buffers(0, &[view]);
    assert!(state.input_buffers(&list, 1, false));
    assert_eq!(input_host_delta(before), [1, 0]);
    let clipped = state.input_copies[0].1.clone();
    assert!(!Arc::ptr_eq(&original, &clipped));
    assert_eq!(clipped.left(address), 64);
    assert_eq!(super::backed_view_size(96, clipped.left(address)), 64);
    assert_eq!(super::index_view_size(96, clipped.left(address)), Some(64));
    assert_eq!(state.input_copies[0].3, 32);
    assert!(list.refresh_asked(&original, address as usize, 32));
    assert!(list.refresh_asked(&clipped, address as usize, 32));
    stabilize(&mut state);
    let before = input_host_counts();
    state.set_vertex_buffers(0, &[view]);
    assert!(state.input_buffers(&list, 1, false));
    assert_eq!(input_host_delta(before), [0, 0]);

    drop(state);
    list.close();
    list.release();
    crate::wcheap::released(adjacent, 0);
    assert_eq!(crate::regions::taken_now()[0], 0);
}

// Keep the pre-change setter as a local control. The expensive binding path
// and real D3D12 list are identical. In particular old refresh and new use
// notes remain the production implementations, not simulated work.
fn input_host_set(state: &mut State, views: &[VertexView], index: &IndexView, old: bool) {
    if old {
        state.input_vertex = None;
        for (i, view) in views.iter().enumerate() {
            if let Some(slot) = state.vertex.get_mut(i) {
                *slot = *view;
            }
        }
        state.input_index = None;
        state.index = *index;
    } else {
        state.set_vertex_buffers(0, views);
        state.set_index_buffer(Some(index));
    }
}

#[test]
#[ignore = "hardware CPU recording benchmark, run separately with --release; no submission"]
fn input_recordings_host_component_bench() {
    if !isolated("input_recordings_host_component_bench") {
        return;
    }
    let Some(device) = hardware() else {
        eprintln!("SKIPPED: no compatible D3D12 hardware for recording benchmark");
        return;
    };
    use std::{hint::black_box, time::Instant};
    const N: usize = 2048;
    const SERIES: usize = 7;
    let bytes = Box::new([0u32; 2048]);
    let at = bytes.as_ptr() as usize;
    let address = at as u64;
    let _guard = crate::bufobj::TestUploaded::register(at, 8192);
    let object = crate::bufobj::at(at).expect("test object");
    crate::shadow::register_object(object.clone());
    let index0 = IndexView { address: address + 4096, size: 64, format: 57 };
    let index1 = IndexView { address: address + 4160, ..index0 };

    for count in [1usize, 2, 8, 32] {
        let mask = u32::MAX >> (32 - count);
        let views0: Vec<_> = (0..count).map(|i| VertexView {
            address: address + i as u64 * 64, size: 64, stride: 16,
        }).collect();
        let mut views1 = views0.clone();
        views1[0].address += 2048;
        for (case, period) in [("repeat", 0usize), ("mixed", 4), ("change", 1)] {
            let sample = |old: bool| {
                let list = device.new_list().expect("bounded new list");
                let mut state = State::default();
                input_host_set(&mut state, &views0, &index0, old);
                input_host_warm(&mut state, &list, mask);
                let before_key = (list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current());
                #[cfg(feature = "diagnostics")]
                let calls = input_host_counts();
                let start = Instant::now();
                for i in 0..N {
                    let alternate = period != 0 && ((i + 1) / period) % 2 != 0;
                    let views = if alternate { &views1 } else { &views0 };
                    let index = if alternate { &index1 } else { &index0 };
                    input_host_set(&mut state, black_box(views), black_box(index), old);
                    assert!(black_box(state.input_buffers(&list, mask, true)));
                }
                let ns = start.elapsed().as_nanos() as f64 / N as f64;
                assert_eq!(
                    (list.refresh_key(), crate::descriptor::stage::seq(), crate::frame::current()),
                    before_key, "timed sample changed generation"
                );
                #[cfg(feature = "diagnostics")]
                {
                    let expected = if old { N } else if period == 0 { 0 } else { N / period };
                    assert_eq!(input_host_delta(calls), [expected as u64; 2]);
                }
                assert_eq!(state.input_copies.len(), count + 1);
                drop(state);
                list.close();
                list.release();
                ns
            };
            let mut old = Vec::new();
            let mut new = Vec::new();
            for i in 0..SERIES {
                if i % 2 == 0 {
                    old.push(sample(true)); new.push(sample(false));
                } else {
                    new.push(sample(false)); old.push(sample(true));
                }
            }
            old.sort_by(f64::total_cmp);
            new.sort_by(f64::total_cmp);
            eprintln!("input host {count} {case}: old {old:?}, new {new:?}; median ns {:.2} -> {:.2}; diagnostics={}",
                old[SERIES / 2], new[SERIES / 2], cfg!(feature = "diagnostics"));
        }
    }
    crate::shadow::let_go_object(&object);
}
