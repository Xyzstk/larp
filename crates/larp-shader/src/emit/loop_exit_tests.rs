//! `LARP_LOOP_EXIT`'s stuck flag (`lower.rs` `stuck_flag`, an internal i32 global in DXIL
//! address space 0, HLSL's `static`) is each invocation's own, and only loops in a nest use it:
//! two synthetic console compute programs in which only some lanes meet the iteration limit are
//! translated, validated and run on the host GPU and on WARP, and every lane reports what its
//! loops did.
//!
//! [`nested_program`] has a loop in a loop: a lane stopped in the inner one leaves the outer one
//! too. Were the flag shared by the lanes of a wave, a group or the dispatch, lanes that never
//! met the limit would leave it as well.
//!
//! [`program`] has two loops one after the other (wave32, 64 threads a group, several groups):
//!
//! - loop A: lanes with `(tid & 3) | group == 0` (every fourth lane of group 0) never leave
//!   by their own test, so they meet the compute limit (4,096); every other lane leaves after
//!   one iteration;
//! - loop B: every lane runs 8 iterations, the stopped ones too.
//!
//! Each lane stores `A << 16 | B`.

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::buffer_tests::gpu::{ONE_AT_A_TIME, buffer, device, execute_and_wait, transition};
use super::host::Host;
use super::{HostShader, lower, validator};
use crate::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use crate::{io, ir, resource, structure};

const THREADS: u32 = 64;
const GROUPS: u32 = 4;
const EXEC_LO: u32 = 126;
const VCC_LO: u32 = 106;

const fn s_mov_b32(sdst: u32, src0: u32) -> u32 {
    0xBE80_0300 | sdst << 16 | src0
}
const fn s_and_b32(sdst: u32, src0: u32, src1: u32) -> u32 {
    0x8000_0000 | 0x0E << 23 | sdst << 16 | src1 << 8 | src0
}
/// SOPP with a branch offset in dwords from the next instruction.
const fn sopp(op: u32, offset: i16) -> u32 {
    0xBF80_0000 | op << 16 | offset as u16 as u32
}
const fn vop1_mov(vdst: u32, src0: u32) -> u32 {
    0x7E00_0200 | vdst << 17 | src0
}
const fn vop2(op: u32, vdst: u32, src0: u32, vsrc1: u32) -> u32 {
    op << 25 | vdst << 17 | (vsrc1 & 0xFF) << 9 | src0
}
const fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
    0x7C00_0000 | op << 17 | (vsrc1 & 0xFF) << 9 | src0
}
const V: u32 = 256;
const fn inline(n: u32) -> u32 {
    128 + n
}
const V_LSHLREV_B32: u32 = 0x1A;
const V_AND_B32: u32 = 0x1B;
const V_OR_B32: u32 = 0x1C;
const V_ADD_NC_U32: u32 = 0x25;
const V_CMP_EQ_U32: u32 = 0xC2;
const V_CMP_GT_U32: u32 = 0xC4;
const S_BRANCH: u32 = 0x02;
const S_CBRANCH_EXECZ: u32 = 0x08;

/// The console program (see the module notes). User SGPRs: s0..s3 root constants, s4 the
/// table of the output buffer; s5 the group id.
fn program() -> Vec<u32> {
    let mut w = vec![
        s_mov_b32(21, 5), // s21 = group id
        s_mov_b32(5, inline(0)),
    ];
    // s_load_dwordx4 s[8:11], s[4:5], 0
    w.extend([0x3D << 26 | 0x02 << 18 | 8 << 6 | 4 >> 1, 125 << 25]);
    w.extend([
        vop1_mov(1, inline(0)),           // v1 = loop A count
        vop1_mov(3, inline(0)),           // v3 = loop B count
        vop2(V_AND_B32, 2, inline(3), V), // v2 = tid & 3
        vop2(V_OR_B32, 2, 21, V + 2),     // v2 |= group
        s_mov_b32(20, EXEC_LO),           // s20 = exec
        // A: header
        vop2(V_ADD_NC_U32, 1, inline(1), V + 1),
        vopc(V_CMP_EQ_U32, inline(0), V + 2), // stay while v2 == 0
        s_and_b32(EXEC_LO, EXEC_LO, VCC_LO),
        sopp(S_CBRANCH_EXECZ, 1), // -> A exit
        sopp(S_BRANCH, -5),       // A latch -> A header
        // A exit
        s_mov_b32(EXEC_LO, 20),
        // B: header
        vop2(V_ADD_NC_U32, 3, inline(1), V + 3),
        vopc(V_CMP_GT_U32, inline(8), V + 3), // stay while 8 > v3
        s_and_b32(EXEC_LO, EXEC_LO, VCC_LO),
        sopp(S_CBRANCH_EXECZ, 1), // -> B exit
        sopp(S_BRANCH, -5),       // B latch -> B header
        // B exit
        s_mov_b32(EXEC_LO, 20),
        vop2(V_LSHLREV_B32, 4, inline(16), V + 1), // v4 = A << 16
        vop2(V_OR_B32, 4, V + 4, V + 3),           // v4 |= B
        vop1_mov(5, 21),                           // v5 = group
        vop2(V_LSHLREV_B32, 5, inline(6), V + 5),  // v5 = group * 64
        vop2(V_ADD_NC_U32, 5, V + 5, V),           // v5 += tid
        vop2(V_LSHLREV_B32, 5, inline(2), V + 5),  // v5 *= 4
    ]);
    // buffer_store_dword v4, v5, s[8:11], 0 offen
    w.extend([
        0xE000_0000 | 0x1C << 18 | 1 << 12,
        0x80 << 24 | (8 >> 2) << 16 | 4 << 8 | 5,
    ]);
    w.push(sopp(0x01, 0)); // s_endpgm
    w
}

/// A nested pair of loops (see [`a_stuck_inner_loop_leaves_the_loop_around_it`]): loop O runs
/// 8 passes; on each, loop I runs once, or never leaves by its own test on the lanes of
/// [`program`]'s loop A. Each lane stores `I << 8 | O`, I counted over all of O's passes.
fn nested_program() -> Vec<u32> {
    nested_program_with(false)
}

/// [`nested_program`]; with `unfolded` a second branch leads to loop O's latch (never taken: the
/// mask is not empty there), so loop O's limit cannot leave through its exit branch and only
/// loop I is folded.
fn nested_program_with(unfolded: bool) -> Vec<u32> {
    let mut w = vec![
        s_mov_b32(21, 5), // s21 = group id
        s_mov_b32(5, inline(0)),
    ];
    // s_load_dwordx4 s[8:11], s[4:5], 0
    w.extend([0x3D << 26 | 0x02 << 18 | 8 << 6 | 4 >> 1, 125 << 25]);
    w.extend([
        vop1_mov(1, inline(0)),           // v1 = loop I count, all passes
        vop1_mov(6, inline(0)),           // v6 = loop O count
        vop2(V_AND_B32, 2, inline(3), V), // v2 = tid & 3
        vop2(V_OR_B32, 2, 21, V + 2),     // v2 |= group
        s_mov_b32(20, EXEC_LO),           // s20 = exec
        // O: header
        vop2(V_ADD_NC_U32, 6, inline(1), V + 6),
        s_mov_b32(22, EXEC_LO), // s22 = exec at I
        // I: header
        vop2(V_ADD_NC_U32, 1, inline(1), V + 1),
        vopc(V_CMP_EQ_U32, inline(0), V + 2), // stay while v2 == 0
        s_and_b32(EXEC_LO, EXEC_LO, VCC_LO),
        sopp(S_CBRANCH_EXECZ, 1), // -> I exit
        sopp(S_BRANCH, -5),       // I latch -> I header
        // I exit
        s_mov_b32(EXEC_LO, 22),
    ]);
    if unfolded {
        w.push(sopp(S_CBRANCH_EXECZ, 3)); // -> O latch
    }
    w.extend([
        vopc(V_CMP_GT_U32, inline(8), V + 6), // stay while 8 > v6
        s_and_b32(EXEC_LO, EXEC_LO, VCC_LO),
        sopp(S_CBRANCH_EXECZ, 1), // -> O exit
        sopp(S_BRANCH, if unfolded { -13 } else { -12 }), // O latch -> O header
        // O exit
        s_mov_b32(EXEC_LO, 20),
        vop2(V_LSHLREV_B32, 4, inline(8), V + 1), // v4 = I << 8
        vop2(V_OR_B32, 4, V + 4, V + 6),          // v4 |= O
        vop1_mov(5, 21),                          // v5 = group
        vop2(V_LSHLREV_B32, 5, inline(6), V + 5), // v5 = group * 64
        vop2(V_ADD_NC_U32, 5, V + 5, V),          // v5 += tid
        vop2(V_LSHLREV_B32, 5, inline(2), V + 5), // v5 *= 4
    ]);
    // buffer_store_dword v4, v5, s[8:11], 0 offen
    w.extend([
        0xE000_0000 | 0x1C << 18 | 1 << 12,
        0x80 << 24 | (8 >> 2) << 16 | 4 << 8 | 5,
    ]);
    w.push(sopp(0x01, 0)); // s_endpgm
    w
}

fn translate() -> HostShader {
    translate_words(program())
}

/// `words` (a program of the shape of [`program`]) as the console's compute program.
fn native_program(words: Vec<u32>) -> NativeProgram {
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 8,
        layout: vec![
            RootParam {
                root: RootType::Constants,
                table_offset_dwords: 0,
                sgprs: 4,
                base_register: 0,
                user_data: 0,
                slot: 0,
            },
            RootParam {
                root: RootType::Table,
                table_offset_dwords: 0,
                sgprs: 1,
                base_register: 0,
                user_data: 4,
                slot: 1,
            },
        ],
        used: vec![UsedResource {
            kind: ResourceType::Uav,
            root: RootType::Table,
            table_offset_dwords: 0,
            lower_bound: 0,
            stride: 0,
            dwords: 4,
            user_data: 4,
            slot: 1,
        }],
        io: StageIo::Cs(ComputeIo {
            rsrc2: 5 << 1 | 1 << 7, // 5 user SGPRs (s0..s4), the group id in s5
            threads: [THREADS, 1, 1],
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

/// `words` (a program of the shape of [`program`]) lowered, with no host GPU.
fn lower_words(words: Vec<u32>) -> lower::Lowered {
    let native = native_program(words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res =
        resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    })
    .expect("lower")
}

/// `words` (a program of the shape of [`program`]) translated.
fn translate_words(words: Vec<u32>) -> HostShader {
    let native = native_program(words);
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res =
        resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, &native).expect("io::raise");
    let l = lower::lower(&lower::Parts {
        native: &native,
        p: &p,
        st: &st,
        io: &io,
        res: &res,
        inputs: Vec::new(),
        outputs: Vec::new(),
        prims: Vec::new(),
        mesh_stride: 0,
    })
    .expect("lower");
    HostShader {
        stage: HwStage::Cs,
        dxil: l.dxil,
        user_data: l.user_data,
        static_samplers: Vec::new(),
        samplers: l.samplers,
        root_cbvs: l.root_cbvs,
        root_srvs: l.root_srvs,
        root_uavs: l.root_uavs,
        root_indexed_views: res.root_indexed_views.clone(),
        half_views: l.half_views,
        half_accesses: l.half_accesses,
        lds_meetings: l.lds_meetings,
        constant_reads: l.constant_reads,
        slot_views: l.slot_views,
        promoted_srvs: l.promoted_srvs,
    }
}

/// Runs `GROUPS` groups of `shader`; the dword each invocation stored.
fn dispatch(host: &Host, shader: &HostShader) -> Result<Vec<u32>, String> {
    let (root, pso) = host.compute_pipeline(shader)?;
    let device = &host.device;
    let words = (THREADS * GROUPS) as u64;
    let e = |e: windows::core::Error| e.to_string();
    // SAFETY: D3D12 calls on live objects with valid descriptions; every object the list
    // uses goes to `execute_and_wait`, which keeps it until the list finishes or the device
    // is removed, and `back` is read only after it returns `Ok`.
    unsafe {
        let queue: ID3D12CommandQueue = device
            .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                ..Default::default()
            })
            .map_err(e)?;
        let alloc: ID3D12CommandAllocator = device
            .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
            .map_err(e)?;
        let list: ID3D12GraphicsCommandList = device
            .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
            .map_err(e)?;
        let target = buffer(
            device,
            4 * words,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        );
        let zeros = buffer(
            device,
            1 << 16,
            D3D12_HEAP_TYPE_DEFAULT,
            D3D12_RESOURCE_STATE_COMMON,
        );
        let back = buffer(
            device,
            4 * words,
            D3D12_HEAP_TYPE_READBACK,
            D3D12_RESOURCE_STATE_COPY_DEST,
        );
        let heap: ID3D12DescriptorHeap = device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
                NumDescriptors: 1,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })
            .map_err(e)?;
        let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_TYPELESS,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: words as u32,
                    Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                    ..Default::default()
                },
            },
        };
        device.CreateUnorderedAccessView(
            &target,
            None,
            Some(&uav),
            heap.GetCPUDescriptorHandleForHeapStart(),
        );
        list.SetDescriptorHeaps(&[Some(heap.clone())]);
        list.SetComputeRootSignature(&root);
        list.SetPipelineState(&pso);
        // Root views after the user data, by slot then kind (`Host::root_signature_for`);
        // every one reads zeros, so the table's list (t252) names heap slot 0.
        let mut views: Vec<(u8, u8)> = shader
            .root_cbvs
            .iter()
            .map(|&r| (r, 0))
            .chain(shader.root_srvs.iter().map(|&r| (r, 1)))
            .chain(shader.root_uavs.iter().map(|&r| (r, 2)))
            .collect();
        views.sort_unstable();
        views.dedup();
        let zero_va = zeros.GetGPUVirtualAddress();
        let mut scratch = Vec::new();
        for (k, &(_, kind)) in views.iter().enumerate() {
            let param = 1 + k as u32;
            match kind {
                0 => list.SetComputeRootConstantBufferView(param, zero_va),
                1 => list.SetComputeRootShaderResourceView(param, zero_va),
                _ => {
                    let b = buffer(
                        device,
                        1 << 16,
                        D3D12_HEAP_TYPE_DEFAULT,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    );
                    list.SetComputeRootUnorderedAccessView(param, b.GetGPUVirtualAddress());
                    scratch.push(b);
                }
            }
        }
        let ud = vec![0u32; shader.user_data_dwords().max(1) as usize];
        list.SetComputeRoot32BitConstants(0, ud.len() as u32, ud.as_ptr().cast(), 0);
        list.Dispatch(GROUPS, 1, 1);
        list.ResourceBarrier(&[transition(
            &target,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.CopyBufferRegion(&back, 0, &target, 0, 4 * words);
        list.Close().map_err(e)?;
        let mut keep: Vec<windows::core::IUnknown> = vec![
            queue.cast().map_err(e)?,
            alloc.cast().map_err(e)?,
            list.cast().map_err(e)?,
            heap.cast().map_err(e)?,
            root.cast().map_err(e)?,
            pso.cast().map_err(e)?,
            target.cast().map_err(e)?,
            zeros.cast().map_err(e)?,
            back.cast().map_err(e)?,
        ];
        for b in &scratch {
            keep.push(b.cast().map_err(e)?);
        }
        execute_and_wait(device, &queue, &list, keep)?;
        let mut p = std::ptr::null_mut();
        back.Map(0, None, Some(&mut p)).map_err(e)?;
        let out = std::slice::from_raw_parts(p.cast::<u32>(), words as usize).to_vec();
        back.Unmap(0, None);
        Ok(out)
    }
}

/// `cargo test -p larp-shader --lib a_lane_stopped -- --ignored --nocapture` (the test turns
/// `LARP_LOOP_EXIT` on for itself).
#[test]
#[ignore = "runs on the host GPU and WARP"]
fn a_lane_stopped_in_one_loop_runs_the_next_loop_whole() {
    let _switch = LoopExit::on();
    if larp_core::agility::tests_lack_shader_model_6_6() {
        eprintln!("SM 6.6 runtime unavailable; skipped");
        return;
    }
    assert_eq!(
        super::loop_limit(),
        lower::LOOP_LIMIT,
        "a compute loop's limit is then 4,096"
    );
    let shader = translate();
    // Validated where dxil.dll is, as the other GPU tests are.
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut ran = 0;
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let host = match device(warp) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("no SM 6.6 {label} device ({e}); skipped");
                continue;
            }
        };
        let got = dispatch(&host, &shader).unwrap_or_else(|e| panic!("{label}: {e}"));
        let (mut stuck, mut free) = (0, 0);
        for (i, &w) in got.iter().enumerate() {
            let (tid, group) = (i as u32 % THREADS, i as u32 / THREADS);
            let (a, b) = (w >> 16, w & 0xFFFF);
            if tid & 3 == 0 && group == 0 {
                // stopped by the limit in loop A; loop B, which is not around it, runs as ever
                assert!(
                    a >= 4095 && b == 8,
                    "{label}: group {group} lane {tid}: A {a} B {b}"
                );
                stuck += 1;
            } else {
                assert!(
                    a == 1 && b == 8,
                    "{label}: group {group} lane {tid}: A {a} B {b}, want A 1 B 8"
                );
                free += 1;
            }
        }
        // SAFETY: plain DXGI calls with valid out pointers.
        let adapter = unsafe {
            windows::Win32::Graphics::Dxgi::CreateDXGIFactory2::<
                windows::Win32::Graphics::Dxgi::IDXGIFactory4,
            >(windows::Win32::Graphics::Dxgi::DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|f| {
                f.EnumAdapterByLuid::<windows::Win32::Graphics::Dxgi::IDXGIAdapter1>(
                    host.device.GetAdapterLuid(),
                )
            })
            .and_then(|a| a.GetDesc1())
            .map(|d| {
                String::from_utf16_lossy(&d.Description)
                    .trim_end_matches('\0')
                    .to_owned()
            })
            .unwrap_or_default()
        };
        eprintln!(
            "{label} ({adapter}): {stuck} lanes met the limit (A {}, B 8), {free} did not (A 1, B 8); first words {:08x?}",
            got[0] >> 16,
            &got[..8]
        );
        ran += 1;
    }
    if ran == 0 {
        eprintln!("no SM 6.6 hardware or WARP device; skipped");
        return;
    }
}

/// A lane stopped by the limit in an inner loop leaves the loop around it at that loop's next
/// latch, and so runs the inner loop's limit once, not once a pass of the outer loop (limit x
/// passes). `cargo test -p larp-shader --lib a_stuck_inner_loop -- --ignored` (the test turns
/// `LARP_LOOP_EXIT` on for itself).
#[test]
#[ignore = "runs on the host GPU and WARP"]
fn a_stuck_inner_loop_leaves_the_loop_around_it() {
    // one run of I to its limit, then O leaves at its first latch
    run_nested(nested_program(), 4095..=4097, 1);
}

/// Around an inner loop that a lane was stopped in, a loop that is not folded runs all its
/// passes, as it does not leave by the flag; the inner loop then leaves at its first latch on each
/// further pass, so its limit does not multiply here either. Run as the test above.
#[test]
#[ignore = "runs on the host GPU and WARP"]
fn a_stuck_inner_loop_does_not_run_to_its_limit_again_in_an_unfolded_loop() {
    // one run of I to its limit, then one pass of I on each of O's seven others
    run_nested(nested_program_with(true), 4102..=4104, 8);
}

/// Runs `words` ([`nested_program_with`]) on the host GPU and WARP: the lanes that never leave
/// loop I by their own test must count `inner_of_stuck` passes of it and `outer_of_stuck` of loop
/// O, all others 8 and 8.
fn run_nested(words: Vec<u32>, inner_of_stuck: std::ops::RangeInclusive<u32>, outer_of_stuck: u32) {
    let _switch = LoopExit::on();
    if larp_core::agility::tests_lack_shader_model_6_6() {
        eprintln!("SM 6.6 runtime unavailable; skipped");
        return;
    }
    let shader = translate_words(words);
    // Validated where dxil.dll is, as the other GPU tests are.
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = shader.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut ran = 0;
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let host = match device(warp) {
            Ok(host) => host,
            Err(e) => {
                eprintln!("no SM 6.6 {label} device ({e}); skipped");
                continue;
            }
        };
        let got = dispatch(&host, &shader).unwrap_or_else(|e| panic!("{label}: {e}"));
        for (i, &w) in got.iter().enumerate() {
            let (tid, group) = (i as u32 % THREADS, i as u32 / THREADS);
            let (inner, outer) = (w >> 8, w & 0xFF);
            if tid & 3 == 0 && group == 0 {
                assert!(
                    inner_of_stuck.contains(&inner) && outer == outer_of_stuck,
                    "{label}: group {group} lane {tid}: I {inner} O {outer}, want I {inner_of_stuck:?} O {outer_of_stuck}"
                );
            } else {
                assert!(
                    inner == 8 && outer == 8,
                    "{label}: group {group} lane {tid}: I {inner} O {outer}, want I 8 O 8"
                );
            }
        }
        eprintln!("{label}: first words {:08x?}", &got[..8]);
        ran += 1;
    }
    if ran == 0 {
        eprintln!("no SM 6.6 hardware or WARP device; skipped");
    }
}

/// `LARP_LOOP_FOLD` as `fold` and `LARP_LOOP_EXIT` off on this thread for `f`.
fn folding<T>(fold: super::LoopFold, f: impl FnOnce() -> T) -> T {
    let _exit = LoopExit::set(false);
    crate::scope::with_cell(&super::LOOP_FOLD_FOR_TEST, Some(fold), f)
}

const S_BARRIER: u32 = 0xBF8A_0000;

/// Lanes with `(tid & 3) | group == 0` never leave the loop by their own test, the others leave
/// after `tid & 7` passes. A pass goes back by one of two jumps, by turns. All meet at a
/// barrier behind the loop (`barrier`), and store their passes.
fn two_ways_back(barrier: bool) -> Vec<u32> {
    let mut w = vec![
        s_mov_b32(21, 5), // s21 = group id
        s_mov_b32(5, inline(0)),
    ];
    // s_load_dwordx4 s[8:11], s[4:5], 0
    w.extend([0x3D << 26 | 0x02 << 18 | 8 << 6 | 4 >> 1, 125 << 25]);
    w.extend([
        vop1_mov(1, inline(0)),           // v1 = passes
        vop2(V_AND_B32, 2, inline(3), V), // v2 = tid & 3
        vop2(V_OR_B32, 2, 21, V + 2),     // v2 |= group
        vop2(V_AND_B32, 6, inline(7), V), // v6 = tid & 7
        s_mov_b32(20, EXEC_LO),           // s20 = exec
        s_mov_b32(23, inline(0)),         // s23 = 0, the turn
        // header
        vopc(V_CMP_EQ_U32, inline(0), V + 2),     // vcc = never leaves
        s_mov_b32(22, VCC_LO),
        vopc(V_CMP_GT_U32, V + 6, V + 1),         // vcc = v6 > v1
        0x8000_0000 | 0x10 << 23 | VCC_LO << 16 | 22 << 8 | VCC_LO, // vcc |= s22
        s_and_b32(EXEC_LO, EXEC_LO, VCC_LO),
        sopp(S_CBRANCH_EXECZ, 8),                 // -> the exit
        0x8000_0000 | 0x12 << 23 | 23 << 16 | inline(1) << 8 | 23, // s23 ^= 1
        0xBF00_0000 | 0x06 << 16 | inline(0) << 8 | 23,            // s_cmp_eq_u32 s23, 0
        sopp(0x04, 2),                            // s_cbranch_scc0 -> the other jump
        vop2(V_ADD_NC_U32, 1, inline(1), V + 1),
        sopp(S_BRANCH, -11),
        vop2(V_ADD_NC_U32, 1, inline(1), V + 1),
        sopp(S_BRANCH, -13),
        sopp(0x00, 0), // s_nop, not reached
        // the exit
        s_mov_b32(EXEC_LO, 20),
    ]);
    w.extend(barrier.then_some(S_BARRIER));
    w.extend([
        vop1_mov(4, V + 1),
        vop1_mov(5, 21),                          // v5 = group
        vop2(V_LSHLREV_B32, 5, inline(6), V + 5), // v5 = group * 64
        vop2(V_ADD_NC_U32, 5, V + 5, V),          // v5 += tid
        vop2(V_LSHLREV_B32, 5, inline(2), V + 5), // v5 *= 4
    ]);
    // buffer_store_dword v4, v5, s[8:11], 0 offen
    w.extend([
        0xE000_0000 | 0x1C << 18 | 1 << 12,
        0x80 << 24 | (8 >> 2) << 16 | 4 << 8 | 5,
    ]);
    w.push(sopp(0x01, 0)); // s_endpgm
    w
}

/// Conditional branches of a DXIL function.
fn conditional_branches(dxil: &[u8]) -> usize {
    let mut n = 0;
    lower::int_image_load_tests::dxil_records(dxil, |block, code, ops| {
        n += usize::from(block == Some(12) && code == 11 && ops.len() == 3);
    });
    n
}

/// With the limit at the loop's way out, neither jump back has a branch out of the program.
#[test]
fn a_loop_before_a_barrier_meets_its_limit_where_it_leaves() {
    use super::LoopFold::{All, Barriers, Off};
    let lower = |fold, barrier| folding(fold, || lower_words(two_ways_back(barrier)));
    let (off, on) = (lower(Off, true), lower(Barriers, true));
    assert_eq!(conditional_branches(&on.dxil) + 2, conditional_branches(&off.dxil));
    assert!(off.private_globals.is_empty());
    assert_eq!(on.private_globals, [(2, 1)], "a lane it stopped is known as stuck");
    // Only programs with a barrier, unless all are asked for.
    let off = conditional_branches(&lower(Off, false).dxil);
    assert_eq!(conditional_branches(&lower(Barriers, false).dxil), off);
    assert_eq!(conditional_branches(&lower(All, false).dxil) + 2, off);
    // Loops one in another share the flag, as under `LARP_LOOP_EXIT`.
    assert_eq!(folding(All, || lower_words(nested_program())).private_globals, [(4, 2)]);
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        let mut copy = on.dxil.clone();
        v.validate(&mut copy).expect("DXIL validation failed");
    }
}

#[test]
fn loops_are_folded_as_asked() {
    use super::LoopFold::{self, All, Barriers, Off};
    for v in [None, Some(""), Some("junk"), Some(" 0 ")] {
        assert_eq!(LoopFold::read(v), Off, "{v:?}");
    }
    assert_eq!(LoopFold::read(Some("Barriers")), Barriers);
    assert_eq!(LoopFold::read(Some("1")), Barriers);
    assert_eq!(LoopFold::read(Some("ALL")), All);
}

/// Every lane passes the barrier and stores: those the limit stopped too. `cargo test -p
/// larp-shader --lib every_lane_passes_the_barrier -- --ignored`.
#[test]
#[ignore = "runs on the host GPU and WARP"]
fn every_lane_passes_the_barrier_behind_a_folded_loop() {
    if larp_core::agility::tests_lack_shader_model_6_6() {
        eprintln!("SM 6.6 runtime unavailable; skipped");
        return;
    }
    let shader = folding(super::LoopFold::Barriers, || translate_words(two_ways_back(true)));
    let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for (label, warp) in [("hardware", false), ("warp", true)] {
        let Ok(host) = device(warp) else {
            eprintln!("no SM 6.6 {label} device; skipped");
            continue;
        };
        let got = dispatch(&host, &shader).unwrap_or_else(|e| panic!("{label}: {e}"));
        for (i, &passes) in got.iter().enumerate() {
            let (tid, group) = (i as u32 % THREADS, i as u32 / THREADS);
            let want = if tid & 3 == 0 && group == 0 { 4096 } else { tid & 7 };
            assert_eq!(passes, want, "{label}: group {group} lane {tid}");
        }
        eprintln!("{label}: {} lanes", got.len());
    }
}

/// `LARP_LOOP_EXIT` set for this thread's translations ([`super::loop_exit`]) while it lives.
struct LoopExit;

impl LoopExit {
    fn set(on: bool) -> Self {
        super::LOOP_EXIT_FOR_TEST.set(Some(on));
        Self
    }

    fn on() -> Self {
        Self::set(true)
    }
}

impl Drop for LoopExit {
    fn drop(&mut self) {
        super::LOOP_EXIT_FOR_TEST.set(None);
    }
}

/// The lowering of [`nested_program`], with no GPU (CI runs it). With `LARP_LOOP_EXIT` on,
/// loop I's and loop O's latch branches are both folded and share one thread-private flag:
/// loop I loads and stores it to set it (`mark_stuck`), loop O loads it to leave
/// (`halt_folded`). So loop O's exit depends on the flag loop I sets, and its limit no longer
/// multiplies loop I's. With the switch off there is no flag. Validated where dxil.dll is.
#[test]
fn nested_folded_loops_share_one_stuck_flag_only_with_the_switch_on() {
    let on = {
        let _switch = LoopExit::set(true);
        lower_words(nested_program())
    };
    let off = {
        let _switch = LoopExit::set(false);
        lower_words(nested_program())
    };
    assert_eq!(on.private_globals, [(2, 1)], "one flag: loop I loads and stores it, loop O loads it");
    assert!(off.private_globals.is_empty(), "{:?}", off.private_globals);
    if let Ok(mut v) = validator::Validator::load(validator::Validator::default_path().as_deref()) {
        for dxil in [&on.dxil, &off.dxil] {
            let mut copy = dxil.clone();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
    }
}

/// Loops one after the other ([`program`]) take no flag: a lane starts each once, so their
/// limits add up and never multiply, and the flag would cost instructions on every pass of
/// every loop.
#[test]
fn loops_in_no_nest_take_no_stuck_flag() {
    let _switch = LoopExit::on();
    let on = lower_words(program());
    assert!(on.private_globals.is_empty(), "{:?}", on.private_globals);
}

/// A distinct one-block loop *after* A and B cannot make A and B nested. The unfolded
/// self-edge's own header has a predecessor in B's exit, but that predecessor is outside it.
#[test]
fn a_later_self_edge_does_not_make_previous_loops_read_the_stuck_flag() {
    let mut words = program();
    let end = words.pop().unwrap();
    words.push(sopp(S_CBRANCH_EXECZ, -1));
    words.push(end);

    let native = native_program(words.clone());
    let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
    let st = structure::structure(&p).unwrap();
    assert!(st.exits.iter().enumerate().any(|(i, e)| matches!(
        e, structure::LaneExit::Branch { taken, not_taken, .. } if *taken == i || *not_taken == i
    )));
    let _switch = LoopExit::on();
    let on = lower_words(words);
    assert!(on.private_globals.is_empty(), "{:?}", on.private_globals);
}

/// Inside a loop that is not folded, a folded loop both sets the flag and leaves by it: nothing
/// else would keep its limit from running again on each pass around it.
#[test]
fn a_folded_loop_in_an_unfolded_one_sets_and_reads_the_flag() {
    let _switch = LoopExit::on();
    let on = lower_words(nested_program_with(true));
    assert_eq!(on.private_globals, [(2, 1)], "loop I loads it to leave, and loads and stores it to set it");
}
