//! What a program reads of the buffer views in its table with `LARP_PROMOTE_SRVS`, against what
//! it reads through the table's list: whole dispatches of [`State`] on a card and on WARP.

use super::State;
use crate::pipeline::{TestReads, test_compute};
use larp_shader::native::{ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

/// Bytes of the title buffer the views are of: a whole host allocation, so the host copy ends
/// with it.
const BYTES: usize = 65536;
/// Dwords the programs store.
const STORED: usize = 5;

/// A view of the title buffer: its format, first element, elements, stride and flags.
#[derive(Clone, Copy)]
struct Seen(DXGI_FORMAT, u32, u32, u32, u32);

const RAW: fn(u32, u32) -> Seen = |first, dwords| Seen(DXGI_FORMAT_R32_TYPELESS, first, dwords, 0, 1);

/// A program that stores the four dwords at `s0` bytes (`checked`), or at the front, of the
/// buffer view at entry 1 of its table, and the view's first dword, through the raw view at
/// entry 0.
fn program(checked: bool, wave64: bool) -> NativeProgram {
    const fn load_descriptor(dst: u32, entry: u32) -> [u32; 2] {
        [0x3D << 26 | 0x02 << 18 | dst << 6 | 4 >> 1, 125 << 25 | 32 * entry]
    }
    const fn buffer_load(op: u32, dst: u32, soffset: u32) -> [u32; 2] {
        [0x3D << 26 | op << 18 | dst << 6 | 12 >> 1, soffset << 25]
    }
    const NO_OFFSET: u32 = 125;
    // s_mov_b32 s5, 0
    let mut words = vec![0xBE80_0000 | 5 << 16 | 0x03 << 8 | 0x80];
    words.extend(load_descriptor(8, 0));
    words.extend(load_descriptor(12, 1));
    words.extend(buffer_load(0x0A, 16, if checked { 0 } else { NO_OFFSET }));
    words.extend(buffer_load(0x08, 20, NO_OFFSET));
    for v in 0..STORED as u32 {
        // v_mov_b32 v, s[16 + v]; buffer_store_dword v, off, s[8:11], 0 offset:4 * v
        words.push(0x7E00_0000 | v << 17 | 1 << 9 | (16 + v));
        words.extend([0x38 << 26 | 0x1C << 18 | 4 * v, 0x80 << 24 | (8 >> 2) << 16 | v << 8]);
    }
    words.push(0xBF81_0000);
    let entry = |kind, table_offset_dwords, stride| UsedResource {
        kind,
        root: RootType::Table,
        table_offset_dwords,
        lower_bound: 0,
        stride,
        dwords: 8,
        user_data: 4,
        slot: 1,
    };
    let param = |root, sgprs, user_data, slot| RootParam {
        root,
        table_offset_dwords: 0,
        sgprs,
        base_register: 0,
        user_data,
        slot,
    };
    NativeProgram {
        stage: HwStage::Cs,
        wave64,
        vgprs: 8,
        layout: vec![param(RootType::Constants, 4, 0, 0), param(RootType::Table, 1, 4, 1)],
        used: vec![entry(ResourceType::Uav, 0, 0), entry(ResourceType::Srv, 8, 16)],
        io: StageIo::Cs(ComputeIo { rsrc2: 5 << 1, threads: [1, 1, 1] }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// Runs the test `name` again in a process of its own with the switch on, on WARP if `warp`:
/// true in that process.
fn isolated(name: &str, warp: bool) -> bool {
    const CHILD: &str = "LARP_TEST_PROMOTED_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(name) {
        return true;
    }
    let mut child = std::process::Command::new(std::env::current_exe().expect("this test binary"));
    child
        .args(["--exact", &format!("draw::promoted_hardware_test::{name}"), "--include-ignored", "--nocapture"])
        .env(CHILD, name)
        .env("LARP_PROMOTE_SRVS", "1")
        .env_remove(crate::host::TEST_WARP);
    if warp {
        child.env(crate::host::TEST_WARP, "1");
    }
    let out = child.output().expect("the test binary started again");
    let report = String::from_utf8_lossy(&out.stdout);
    let notes = String::from_utf8_lossy(&out.stderr);
    eprint!("{notes}");
    assert!(out.status.success() && report.contains("test result: ok. 1 passed;"), "{report}\n{notes}");
    false
}

/// The placed view `seen` of the title buffer at `base`, written at the title slot `handle`.
fn write_view(handle: u64, base: u64, seen: Seen, store: bool) {
    let Seen(format, first, count, stride, flags) = seen;
    let resource = [1, 0, 0, 0, BYTES as u32, 0, 1, 65537, 0, 1, 0, 1, 0, 0];
    let format = format.0 as u32;
    let mut desc = if store {
        [format, 1, first, 0, count, stride, 0, 0, flags, 0, 0, 0, 0, 0, 0, 0]
    } else {
        [format, 1, 5768, 0, first, 0, count, stride, flags, 0, 0, 0, 0, 0, 0, 0]
    };
    (desc[10], desc[11]) = (base as u32, (base >> 32) as u32);
    if store {
        crate::descriptor::create_placed_uav(std::ptr::null(), &resource, &desc, handle);
    } else {
        crate::descriptor::create_placed_srv(std::ptr::null(), &resource, &desc, handle);
    }
}

fn dword(at: usize) -> u32 {
    // Finite as floats and unlike one another.
    0x3F80_0000 + at as u32
}

fn same_reads() {
    let Some(host) = crate::host::host() else {
        eprintln!("SKIPPED: no compatible D3D12 device");
        return;
    };
    eprintln!("adapter vendor {:#x}", crate::host::host_vendor());
    let mut memory = vec![0u32; 4 * BYTES / 4];
    let skip = memory.as_ptr().align_offset(BYTES);
    let base = memory[skip..].as_ptr() as u64;
    for (at, to) in memory[skip..][..BYTES / 4].iter_mut().enumerate() {
        *to = dword(at);
    }
    let out = base + BYTES as u64;
    crate::shadow::register(1, base, BYTES as u64);
    crate::shadow::register(2, out, BYTES as u64);
    let heap = crate::descriptor::registered_test_view_heap();
    let _slots = heap.host().expect("view heap");
    let table = heap.handle(0).unwrap();
    // A transient table of two entries: a shader view at 1, an unordered access view at 0.
    let mut layout = [0u32; 8];
    layout[2] = 2 | 1 << 24;
    layout[3] = 1 << 8;
    layout[6] = 1 << 16;
    write_view(table, out, RAW(0, 64), true);

    let heap_properties = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: 256,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut landed: Option<ID3D12Resource> = None;
    // SAFETY: a live device and a complete description.
    unsafe {
        host.device.CreateCommittedResource(
            &heap_properties,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut landed,
        )
    }
    .expect("a readback buffer");
    let landed = landed.unwrap();

    // Dispatches `pipeline` with `seen` in the table: what it stored, and whether it ran with
    // its tables read through lists.
    let run = |pipeline, seen: Option<Seen>, offset: u32| {
        match seen {
            Some(seen) => write_view(table + 32, base, seen, false),
            None => crate::descriptor::create_srv(std::ptr::null(), std::ptr::null(), &[41, 1, 5768, 0, 0, 0, 4, 0, 0, 0], table + 32),
        }
        let ready = std::time::Instant::now();
        let made = loop {
            if let Some(made) = crate::pipeline::host_pipeline(pipeline) {
                break made;
            }
            assert!(ready.elapsed().as_secs() < 60, "no host pipeline");
            std::thread::yield_now();
        };
        let list = host.new_list().unwrap();
        let mut state = State::default();
        state.set_heaps(&[std::ptr::from_ref(&*heap).cast()]);
        state.set_pipeline(pipeline);
        state.set_constants(true, 0, &[offset, 0, 0, 0], 0);
        state.set_table_noted(true, 1, table, Some(layout.as_ptr() as u64));
        state.dispatch(&list, 1, 1, 1, false);
        assert_eq!(list.draw_counts.take()[1], 1, "the dispatch ran");
        let plain = made.plain().is_some_and(|p| state.host_pipeline == windows::core::Interface::as_raw(&p.pso) as usize);
        list.close();
        host.execute(&[&list]);
        list.release();
        let stored = crate::shadow::find(out, 256).unwrap();
        let copy = host.new_list().unwrap();
        // SAFETY: an open list and live buffers; what the dispatch wrote has run (`execute`).
        unsafe {
            let at = stored.gpu(out) - stored.buffer.GetGPUVirtualAddress();
            copy.list.CopyBufferRegion(&landed, 0, &stored.buffer, at, 256);
        }
        copy.close();
        host.execute(&[&copy]);
        copy.release();
        let mut at = std::ptr::null_mut();
        // SAFETY: a readback buffer of 256 bytes the card is done with.
        let read = unsafe {
            landed.Map(0, None, Some(&mut at)).unwrap();
            let read = at.cast::<[u32; STORED]>().read();
            landed.Unmap(0, None);
            read
        };
        (read, plain)
    };

    let last = BYTES as u32 / 4 - 2;
    let at = |n: &[usize]| -> Option<[u32; STORED]> {
        let mut want = [0; STORED];
        for (to, &n) in want.iter_mut().zip(n) {
            *to = if n == usize::MAX { 0 } else { dword(n) };
        }
        Some(want)
    };
    const NONE: usize = usize::MAX;
    // The view, whether the program's load is checked and at what offset, whether the pipeline
    // must turn to its table's list, and what is read (none: what the host's view gives).
    let cases: &[(&str, Option<Seen>, bool, u32, bool, Option<[u32; STORED]>)] = &[
        ("raw", Some(RAW(4, 64)), false, 0, false, at(&[4, 5, 6, 7, 4])),
        ("raw, begins off 16 bytes", Some(RAW(5, 64)), false, 0, false, at(&[5, 6, 7, 8, 5])),
        ("structured", Some(Seen(DXGI_FORMAT_UNKNOWN, 2, 8, 16, 0)), false, 0, false, at(&[8, 9, 10, 11, 8])),
        ("typed R32_UINT", Some(Seen(DXGI_FORMAT_R32_UINT, 4, 64, 0, 0)), false, 0, true, None),
        ("typed RGBA32_FLOAT", Some(Seen(DXGI_FORMAT_R32G32B32A32_FLOAT, 1, 16, 0, 0)), false, 0, true, None),
        ("raw and strided", Some(Seen(DXGI_FORMAT_R32_TYPELESS, 4, 64, 16, 1)), false, 0, true, None),
        ("raw, two dwords of a load of four", Some(RAW(4, 2)), false, 0, true, at(&[4, 5, NONE, NONE, 4])),
        (
            "structured, two dwords of a load of four",
            Some(Seen(DXGI_FORMAT_UNKNOWN, 3, 1, 8, 0)),
            false,
            0,
            true,
            at(&[6, 7, NONE, NONE, 6]),
        ),
        ("checked, inside", Some(RAW(4, 64)), true, 32, false, at(&[12, 13, 14, 15, 4])),
        ("checked, across the view's end", Some(RAW(4, 6)), true, 16, false, at(&[8, 9, NONE, NONE, 4])),
        ("checked, past the view's end", Some(RAW(4, 6)), true, 64, false, at(&[NONE, NONE, NONE, NONE, 4])),
        (
            "checked, across the view's and the buffer's end",
            Some(RAW(last, 2)),
            true,
            0,
            true,
            at(&[last as usize, last as usize + 1, NONE, NONE, last as usize]),
        ),
        ("checked, typed R32_UINT", Some(Seen(DXGI_FORMAT_R32_UINT, 4, 64, 0, 0)), true, 32, true, None),
        ("null", None, false, 0, false, at(&[])),
    ];
    let mut failed = 0;
    for wave64 in [false, true] {
        let pipelines = [false, true].map(|checked| test_compute(&program(checked, wave64), TestReads::Lists));
        for &(name, seen, checked, offset, lists, want) in cases {
            let through_list = run(pipelines[usize::from(checked)], seen, offset);
            // A pipeline of its own for the case: one that turned to lists stays there.
            let promoted = test_compute(&program(checked, wave64), TestReads::RootViews);
            let first = run(promoted, seen, offset);
            let again = run(promoted, Some(RAW(4, 64)), 0);
            // WARP gives a load at the front of a raw view of fewer than 16 bytes the bytes past
            // the view too, through the table's list; both ways must still read alike.
            let lax = crate::host::host_vendor() == 0x1414 && matches!(seen, Some(Seen(.., count, 0, 1)) if count < 4);
            let good = first.0 == through_list.0
                && want.is_none_or(|want| lax || want == through_list.0)
                && first.1 == lists
                && again == (at(&[4, 5, 6, 7, 4]).unwrap(), lists);
            failed += u32::from(!good);
            eprintln!(
                "{} wave64 {wave64}, {name}: list {:x?}, switch on {:x?} (lists: {}), then a plain raw view {:x?} (lists: {})",
                if good { "ok  " } else { "FAIL" },
                through_list.0,
                first.0,
                first.1,
                again.0,
                again.1,
            );
        }
    }
    // A table that is not there, or that nothing described: the dispatch goes as through the
    // table's list, run or dropped, and never with zeros for a view nobody looked at.
    write_view(table + 32, base, RAW(4, 64), false);
    for (name, bound) in [("no table", false), ("a table nothing described", true)] {
        let ran = |reads| {
            let pipeline = test_compute(&program(false, false), reads);
            let ready = std::time::Instant::now();
            let made = loop {
                if let Some(made) = crate::pipeline::host_pipeline(pipeline) {
                    break made;
                }
                assert!(ready.elapsed().as_secs() < 60, "no host pipeline");
                std::thread::yield_now();
            };
            let list = host.new_list().unwrap();
            let mut state = State::default();
            state.set_heaps(&[std::ptr::from_ref(&*heap).cast()]);
            state.set_pipeline(pipeline);
            state.set_constants(true, 0, &[0; 4], 0);
            if bound {
                state.set_table_noted(true, 1, table, None);
            }
            state.dispatch(&list, 1, 1, 1, false);
            let ran = list.draw_counts.take()[1];
            list.close();
            list.release();
            (ran, made.plain().is_some())
        };
        let (through_list, promoted) = (ran(TestReads::Lists), ran(TestReads::RootViews));
        eprintln!("{name}: list ran {}, switch on ran {} (lists: {})", through_list.0, promoted.0, promoted.1);
        assert_eq!(promoted.0, through_list.0, "{name}");
        // (With a table nothing described the bind ends at the output view, before the other.)
        assert!(promoted.1 || bound, "{name}: the pipeline turned to its tables' lists");
    }
    assert_eq!(failed, 0);
    // SAFETY: a live device.
    unsafe { host.device.GetDeviceRemovedReason() }.unwrap();
}

#[test]
#[ignore = "requires a D3D12 device"]
fn a_promoted_view_reads_what_the_table_reads_on_the_card() {
    if isolated("a_promoted_view_reads_what_the_table_reads_on_the_card", false) {
        same_reads();
    }
}

#[test]
#[ignore = "requires WARP with enhanced barriers"]
fn a_promoted_view_reads_what_the_table_reads_on_warp() {
    if isolated("a_promoted_view_reads_what_the_table_reads_on_warp", true) {
        same_reads();
    }
}
