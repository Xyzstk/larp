//! Regression tests for packed pixel-input interpolation.

use super::container::{self, Psv, SigElement};
use super::lower::match_unused_interpolation;

fn input(col: u8, usage: u8, interp: u8) -> SigElement {
    SigElement {
        name: "TEXCOORD".into(),
        index: 0,
        kind: 0,
        comp: 9,
        interp,
        row: Some(5),
        col,
        cols: 1,
        usage,
        half: false,
    }
}

#[test]
fn unused_float_sibling_follows_only_a_consistent_live_mode() {
    let mut fields = [input(0, 0, 2), input(3, 1, 1), input(2, 0, 2)];
    match_unused_interpolation(&mut fields);
    assert_eq!(fields.each_ref().map(|e| e.interp), [1, 1, 1]);

    let mut conflict = [input(0, 1, 1), input(1, 1, 2), input(2, 0, 4)];
    match_unused_interpolation(&mut conflict);
    assert_eq!(conflict.each_ref().map(|e| e.interp), [1, 2, 4]);
    let mut undefined_candidate = [input(0, 0, 0), input(3, 1, 1)];
    match_unused_interpolation(&mut undefined_candidate);
    assert_eq!(undefined_candidate.each_ref().map(|e| e.interp), [0, 1]);

    let mut undefined_live = [input(0, 0, 2), input(3, 1, 0)];
    match_unused_interpolation(&mut undefined_live);
    assert_eq!(undefined_live.each_ref().map(|e| e.interp), [2, 0]);

    let mut isolated = [
        input(0, 0, 2),
        SigElement {
            row: Some(6),
            ..input(1, 1, 1)
        },
        SigElement {
            row: None,
            ..input(2, 0, 4)
        },
    ];
    match_unused_interpolation(&mut isolated);
    assert_eq!(isolated.each_ref().map(|e| e.interp), [2, 1, 4]);
}

#[test]
fn integer_and_system_value_inputs_do_not_supply_float_interpolation() {
    for (kind, comp) in [(0, 4), (0, 5), (1, 9), (3, 9)] {
        let mut fields = [
            input(0, 0, 2),
            SigElement {
                kind,
                comp,
                ..input(1, 1, 1)
            },
        ];
        match_unused_interpolation(&mut fields);
        assert_eq!(fields[0].interp, 2, "kind={kind}, comp={comp}");
        assert_eq!(fields[1].interp, 1, "kind={kind}, comp={comp}");
    }

    for (kind, comp) in [(1, 9), (0, 4), (0, 5)] {
        let mut unread = [
            SigElement {
                kind,
                comp,
                ..input(0, 0, 2)
            },
            input(1, 1, 1),
        ];
        match_unused_interpolation(&mut unread);
        assert_eq!(unread[0].interp, 2, "kind={kind}, comp={comp}");
        assert_eq!(unread[1].interp, 1, "kind={kind}, comp={comp}");
    }
}

#[test]
fn packed_interpolation_survives_signature_and_psv0_serialization() {
    let mut fields = [input(0, 0, 2), input(3, 1, 1), input(2, 0, 2)];
    let isg1_before = container::signature(&fields, true);
    match_unused_interpolation(&mut fields);
    assert_eq!(fields.each_ref().map(|e| e.interp), [1, 1, 1]);

    let isg1 = container::signature(&fields, true);
    assert_eq!(isg1, isg1_before);
    let parsed = super::signature(&isg1).expect("ISG1 round-trip");
    assert_eq!(
        parsed
            .iter()
            .map(|e| (
                e.row,
                e.col,
                e.cols,
                e.kind,
                e.comp,
                ((1u8 << e.cols) - 1) << e.col
            ))
            .collect::<Vec<_>>(),
        [
            (Some(5), 0, 1, 0, 9, 1),
            (Some(5), 3, 1, 0, 9, 8),
            (Some(5), 2, 1, 0, 9, 4)
        ],
    );

    let psv0 = container::psv(&Psv {
        stage: 0,
        flag: false,
        inputs: &fields,
        outputs: &[],
        prims: &[],
        mesh: None,
        geometry: None,
        bindings: &[],
        threads: [0; 3],
        wave_size: None,
    });
    let interps = super::psv_interps(&psv0, true).expect("PSV0 round-trip");
    assert_eq!(interps.get(&(true, 5, 0, 0)), Some(&1));
    assert_eq!(interps.get(&(true, 5, 3, 0)), Some(&1));
    assert_eq!(interps.get(&(true, 5, 2, 0)), Some(&1));
}

mod struct_lift_tests {
    use std::collections::{HashMap, HashSet};

    use super::super::container::SigElement;
    use super::super::{lift, lower, validator, with_shader_struct_lift};
    use crate::dxbc::Container;
    use crate::native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo,
        UsedResource,
    };
    use crate::{io, ir, resource, structure};

    const S_ENDPGM: u32 = 0xBF81_0000;
    const S_BARRIER: u32 = 0xBF8A_0000;
    const VCC_LO: u32 = 106;
    const EXEC_LO: u32 = 126;

    const fn sop1(op: u32, sdst: u32, ssrc0: u32) -> u32 {
        0xBE80_0000 | sdst << 16 | op << 8 | ssrc0
    }
    const fn sop2(op: u32, sdst: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0x8000_0000 | op << 23 | sdst << 16 | ssrc1 << 8 | ssrc0
    }
    const fn sopc(op: u32, ssrc0: u32, ssrc1: u32) -> u32 {
        0xBF00_0000 | op << 16 | ssrc1 << 8 | ssrc0
    }
    const fn sopp_branch(op: u32, simm16: i16) -> u32 {
        0xBF80_0000 | op << 16 | (simm16 as u16 as u32)
    }
    const fn vop1(op: u32, vdst: u32, src0: u32) -> u32 {
        0x7E00_0000 | vdst << 17 | op << 9 | src0
    }
    const fn vop2(op: u32, vdst: u32, src0: u32, vsrc1: u32) -> u32 {
        op << 25 | vdst << 17 | vsrc1 << 9 | src0
    }
    const fn vopc(op: u32, src0: u32, vsrc1: u32) -> u32 {
        0x7C00_0000 | op << 17 | vsrc1 << 9 | src0
    }
    const fn s_load_dwordx4(dst: u32, base: u32, byte_off: u32) -> [u32; 2] {
        [
            0x3D << 26 | 0x02 << 18 | dst << 6 | (base >> 1),
            125 << 25 | (byte_off & 0x1F_FFFF),
        ]
    }
    const fn s_load_dwordx8(dst: u32, base: u32, byte_off: u32) -> [u32; 2] {
        [
            0x3D << 26 | 0x03 << 18 | dst << 6 | (base >> 1),
            125 << 25 | (byte_off & 0x1F_FFFF),
        ]
    }
    /// MUBUF `buffer_load_dword vdata, vaddr (offen), srsrc, 0` (`offen=true` when `vaddr` is `Some`).
    const fn buffer_load_dword(vdata: u32, vaddr: Option<u32>, srsrc: u32) -> [u32; 2] {
        let offen = if vaddr.is_some() { 1 << 12 } else { 0 };
        let va = match vaddr {
            Some(v) => v,
            None => 0,
        };
        [
            0x38 << 26 | 0x0C << 18 | offen,
            0x80 << 24 | ((srsrc >> 2) & 0x1F) << 16 | vdata << 8 | va,
        ]
    }
    /// MUBUF `buffer_store_dword vdata, off, srsrc, 0`.
    const fn buffer_store_dword(vdata: u32, srsrc: u32) -> [u32; 2] {
        [
            0x38 << 26 | 0x1C << 18,
            0x80 << 24 | ((srsrc >> 2) & 0x1F) << 16 | vdata << 8,
        ]
    }
    /// MIMG 2D `image_load v[vdata:vdata+3], v[vaddr:vaddr+2] (x,y,mip), s[srsrc:srsrc+7]` (`dmask=0xF, dim=2D(1)`).
    const fn image_load_2d(vdata: u32, vaddr: u32, srsrc: u32) -> [u32; 2] {
        [
            0x3C << 26 | 0x00 << 18 | 0xF << 8 | 1 << 3,
            ((srsrc >> 2) & 0x1F) << 16 | vdata << 8 | vaddr,
        ]
    }
    /// MIMG 2D `image_sample_lz v[vdata:vdata+3], v[vaddr:vaddr+1], s[srsrc:srsrc+7], s[ssamp:ssamp+3]`.
    const fn image_sample_lz_2d(vdata: u32, vaddr: u32, srsrc: u32, ssamp: u32) -> [u32; 2] {
        [
            0x3C << 26 | 0x27 << 18 | 0xF << 8 | 1 << 3,
            ((ssamp >> 2) & 0x1F) << 21 | ((srsrc >> 2) & 0x1F) << 16 | vdata << 8 | vaddr,
        ]
    }
    /// MIMG 2D implicit-LOD `image_sample v[vdata:vdata+3], v[vaddr:vaddr+1], s[srsrc:srsrc+7], s[ssamp:ssamp+3]`.
    const fn image_sample_implicit_2d(vdata: u32, vaddr: u32, srsrc: u32, ssamp: u32) -> [u32; 2] {
        [
            0x3C << 26 | 0x20 << 18 | 0xF << 8 | 1 << 3,
            ((ssamp >> 2) & 0x1F) << 21 | ((srsrc >> 2) & 0x1F) << 16 | vdata << 8 | vaddr,
        ]
    }

    fn validate_if_available(dxil: &[u8]) {
        let default = validator::Validator::default_path();
        if let Ok(mut v) = validator::Validator::load(default.as_deref()) {
            let mut copy = dxil.to_vec();
            v.validate(&mut copy).expect("DXIL validation failed");
        }
    }

    fn empty_container() -> Container<'static> {
        Container {
            digest: [0; 16],
            version: (0, 0),
            size: 0,
            parts: Vec::new(),
            raw: &[],
        }
    }

    #[test]
    fn wave_read_lane_first_uses_nounwind_and_passes_validator() {
        use super::super::bitcode::{Attr, Bin, Term};
        use super::super::shader::{Shader, flags};

        let mut s = Shader::new(false);
        s.threads = Some([32, 1, 1]);
        s.flags |= flags::WAVE_OPS;
        let b = s.entry;
        let i32t = s.t.i32;
        let z = s.m.i32(0);
        let tid = s.op(b, "threadId.i32", Attr::ReadNone, i32t, 93, &[z]);
        let one = s.m.i32(1);
        let sum = s.m.bin(b, Bin::Add, tid, one);
        let _first = s.op(b, "waveReadLaneFirst.i32", Attr::NoUnwind, i32t, 118, &[sum]);
        s.m.terminate(b, Term::Ret);
        let dxil = s.finish();
        validate_if_available(&dxil);
    }

    #[test]
    fn struct_lift_eliminates_uniform_load_readfirstlane_and_preserves_uav_and_divergent() {
        // Layout: s[0:3] = root constants (4 SGPRs), s4 = descriptor table base (1 SGPR).
        // Table slot 0 (offset 0x00): 4-dword buffer (SRV or UAV).
        // Table slot 4 (offset 0x10): 4-dword UAV output buffer.
        // Table slot 8 (offset 0x20): 8-dword 2D texture SRV.
        let run_buffer_case = |load_kind: ResourceType, divergent_coord: bool, on: bool| -> Vec<u8> {
            let mut words = vec![
                sop1(0x03, 5, 128), // s_mov_b32 s5, 0
            ];
            words.extend_from_slice(&s_load_dwordx4(8, 4, 0x00));
            words.extend_from_slice(&s_load_dwordx4(12, 4, 0x10));
            if divergent_coord {
                // v1 = v0 (ThreadIdInGroup.x: divergent across lanes!)
                words.push(vop1(0x01, 1, 256));
            } else {
                // v1 = s0 (root constant: wave-uniform!)
                words.push(vop1(0x01, 1, 0));
            }
            // buffer_load_dword v2, v1, s[8:11], 0 offen
            words.extend_from_slice(&buffer_load_dword(2, Some(1), 8));
            // v_add_nc_u32 v3, 1, v2
            words.push(vop2(0x25, 3, 129, 2));
            // v_readfirstlane_b32 s6, v3
            words.push(vop1(0x02, 6, 256 + 3));
            // v_mov_b32 v4, s6
            words.push(vop1(0x01, 4, 6));
            words.extend_from_slice(&buffer_store_dword(4, 12));
            words.push(S_ENDPGM);

            let native = NativeProgram {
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
                used: vec![
                    UsedResource {
                        kind: load_kind,
                        root: RootType::Table,
                        table_offset_dwords: 0,
                        lower_bound: 0,
                        stride: 0,
                        dwords: 4,
                        user_data: 4,
                        slot: 1,
                    },
                    UsedResource {
                        kind: ResourceType::Uav,
                        root: RootType::Table,
                        table_offset_dwords: 4,
                        lower_bound: 0,
                        stride: 0,
                        dwords: 4,
                        user_data: 4,
                        slot: 1,
                    },
                ],
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 5 << 1,
                    threads: [32, 1, 1],
                }),
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
            let st = structure::structure(&p).unwrap();
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
            let io = io::raise(&p, &native).unwrap();
            let was = lower::TEST_HOST_WAVE32.replace(Some(true));
            let res_hs = with_shader_struct_lift(on, || {
                super::super::emit(&empty_container(), &native, &p, &st, &io, &res)
            });
            lower::TEST_HOST_WAVE32.set(was);
            let hs = res_hs.expect("buffer uniformity test shader must emit");
            validate_if_available(&hs.dxil);
            hs.dxil
        };

        // 1. SRV buffer_load at uniform address: OFF emits waveReadLaneFirst (setting `SFI0`
        //    wave-ops feature bit `0x4000`), ON eliminates it completely (`SFI0 & 0x4000 == 0`).
        let srv_off = run_buffer_case(ResourceType::Srv, false, false);
        let srv_on = run_buffer_case(ResourceType::Srv, false, true);
        let has_wrlf = |dxil: &[u8]| {
            let c = Container::parse(dxil).expect("parse DXIL container");
            let sfi0 = c.part(crate::dxbc::FourCC::SFI0).expect("SFI0 part").data;
            let features = u64::from_le_bytes(sfi0[..8].try_into().unwrap());
            features & 0x4000 != 0
        };
        assert!(
            has_wrlf(&srv_off),
            "OFF baseline must emit waveReadLaneFirst on unlisted Wave32 CS"
        );
        assert!(
            !has_wrlf(&srv_on),
            "ON must eliminate waveReadLaneFirst when SRV descriptor + coordinates are uniform"
        );

        // 2. Negative control A: UAV resource at uniform address MUST keep waveReadLaneFirst!
        let uav_on = run_buffer_case(ResourceType::Uav, false, true);
        assert!(
            has_wrlf(&uav_on),
            "UAV buffer_load must NEVER be assumed wave-uniform"
        );

        // 3. Negative control B: SRV resource at divergent thread-ID coordinate MUST keep waveReadLaneFirst!
        let div_on = run_buffer_case(ResourceType::Srv, true, true);
        assert!(
            has_wrlf(&div_on),
            "Divergent coordinate buffer_load must keep waveReadLaneFirst"
        );

        // 4. Positive control B: SRV 2D `image_load` at uniform coordinates eliminates waveReadLaneFirst!
        let run_image_case = |on: bool| -> Vec<u8> {
            let mut words = vec![sop1(0x03, 5, 128)];
            words.extend_from_slice(&s_load_dwordx4(12, 4, 0x10));
            words.extend_from_slice(&s_load_dwordx8(16, 4, 0x20));
            words.push(vop1(0x01, 1, 0)); // v1 = s0 (x)
            words.push(vop1(0x01, 2, 1)); // v2 = s1 (y)
            words.push(vop1(0x01, 3, 128)); // v3 = 0 (mip)
            words.extend_from_slice(&image_load_2d(4, 1, 16));
            words.push(vop2(0x25, 8, 129, 4)); // v_add_nc_u32 v8, 1, v4
            words.push(vop1(0x02, 6, 256 + 8)); // v_readfirstlane_b32 s6, v8
            words.push(vop1(0x01, 9, 6)); // v_mov_b32 v9, s6
            words.extend_from_slice(&buffer_store_dword(9, 12));
            words.push(S_ENDPGM);

            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: false,
                vgprs: 12,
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
                used: vec![
                    UsedResource {
                        kind: ResourceType::Uav,
                        root: RootType::Table,
                        table_offset_dwords: 4,
                        lower_bound: 0,
                        stride: 0,
                        dwords: 4,
                        user_data: 4,
                        slot: 1,
                    },
                    UsedResource {
                        kind: ResourceType::Srv,
                        root: RootType::Table,
                        table_offset_dwords: 8,
                        lower_bound: 0,
                        stride: 0,
                        dwords: 8,
                        user_data: 4,
                        slot: 1,
                    },
                ],
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 5 << 1,
                    threads: [32, 1, 1],
                }),
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let p = ir::build(&native.code, native.wave64, native.vgprs).unwrap();
            let st = structure::structure(&p).unwrap();
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
            let io = io::raise(&p, &native).unwrap();
            let was = lower::TEST_HOST_WAVE32.replace(Some(true));
            let hs = with_shader_struct_lift(on, || {
                super::super::emit(&empty_container(), &native, &p, &st, &io, &res)
            })
            .expect("image_load uniformity test shader must emit");
            lower::TEST_HOST_WAVE32.set(was);
            validate_if_available(&hs.dxil);
            hs.dxil
        };
        assert!(has_wrlf(&run_image_case(false)));
        assert!(!has_wrlf(&run_image_case(true)));

        // 5. Negative control C: Pixel shader `v_readfirstlane_b32` on divergent pixel position `v0`
        //    must NEVER assume `a.all[b]` makes `v_readfirstlane_b32` uniform across helper lanes.
        let ps_words = [
            vop1(0x02, 4, 256), // v_readfirstlane_b32 s4, v0 (SV_Position.x)
            vop1(0x01, 1, 4),   // v_mov_b32 v1, s4
            // exp mrt0 v1, off, off, off done vm
            0x3E << 26 | 1 << 12 | 1 << 11 | 0x1,
            1,
            S_ENDPGM,
        ];
        let ps_native = NativeProgram {
            stage: HwStage::Ps,
            wave64: false,
            vgprs: 4,
            layout: Vec::new(),
            used: Vec::new(),
            io: StageIo::Ps {
                input_addr: 1 << 8, // Position.x in v0
                inputs: Vec::new(),
                patches: Vec::new(),
                cb_shader_mask: 0xF,
                db_shader_control: 0,
            },
            code: ps_words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&ps_native.code, false, 4).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &ps_native.layout, ps_native.stage, Some(&st)).unwrap();
        let stage_io = io::raise(&p, &ps_native).unwrap();
        let ps_parts = lower::Parts {
            native: &ps_native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: vec![SigElement {
                name: "SV_Position".into(),
                index: 0,
                kind: 3,
                comp: 9,
                interp: 4,
                row: Some(0),
                col: 0,
                cols: 4,
                usage: 0,
                half: false,
            }],
            outputs: vec![SigElement {
                name: "SV_Target".into(),
                index: 0,
                kind: 16,
                comp: 9,
                interp: 0,
                row: Some(0),
                col: 0,
                cols: 4,
                usage: 0,
                half: false,
            }],
            prims: Vec::new(),
            mesh_stride: 0,
        };
        let ps_on = with_shader_struct_lift(true, || lower::lower(&ps_parts)).expect("PS lowers");
        validate_if_available(&ps_on.dxil);
        assert!(
            has_wrlf(&ps_on.dxil),
            "PS divergent v_readfirstlane_b32 must keep waveReadLaneFirst + helper-lane select"
        );

        // 6. Negative control D: Dynamically indexed descriptor load (`s_load_dwordx4` with scalar
        //    SGPR offset `s0`) from a table that contains BOTH an `Srv` at offset 0 and a `Uav` at
        //    offset 4 MUST retain `waveReadLaneFirst` (since runtime `s0 = 16` can index the UAV),
        //    whereas a dynamically indexed load from a pure-SRV table (with the output UAV in a
        //    separate table `s6`) eliminates `waveReadLaneFirst`!
        let run_dynamic_table_case = |same_table_uav: bool| -> Vec<u8> {
            // SMEM `s_load_dwordx4 s[8:11], s[4:5], s20` (soffset = s20, imm = false).
            let s_load_dyn_s20 = [0x3D << 26 | 0x02 << 18 | 8 << 6 | (4 >> 1), 20 << 25];
            let mut words = vec![
                sop1(0x03, 5, 128),          // s_mov_b32 s5, 0
                sop1(0x03, 7, 128),          // s_mov_b32 s7, 0
                sop2(0x1E, 20, 0, 128 + 5),  // s_lshl_b32 s20, s0, 5 (computed byte offset)
            ];
            words.extend_from_slice(&s_load_dyn_s20);
            if same_table_uav {
                words.extend_from_slice(&s_load_dwordx4(12, 4, 0x10));
            } else {
                words.extend_from_slice(&s_load_dwordx4(12, 6, 0x00));
            }
            words.push(vop1(0x01, 1, 1)); // v1 = s1 (uniform coordinate)
            words.extend_from_slice(&buffer_load_dword(2, Some(1), 8));
            words.push(vop1(0x02, 16, 256 + 2)); // v_readfirstlane_b32 s16, v2
            words.push(vop1(0x01, 3, 16)); // v_mov_b32 v3, s16
            words.extend_from_slice(&buffer_store_dword(3, 12));
            words.push(S_ENDPGM);

            let mut layout = vec![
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
            ];
            if !same_table_uav {
                layout.push(RootParam {
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    sgprs: 1,
                    base_register: 0,
                    user_data: 6,
                    slot: 2,
                });
            }
            let used = vec![
                UsedResource {
                    kind: ResourceType::Srv,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: if same_table_uav { 4 } else { 0 },
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: if same_table_uav { 4 } else { 6 },
                    slot: if same_table_uav { 1 } else { 2 },
                },
            ];
            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: false,
                vgprs: 8,
                layout,
                used,
                io: StageIo::Cs(ComputeIo {
                    rsrc2: 7 << 1,
                    threads: [32, 1, 1],
                }),
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let p = ir::build(&native.code, false, 8).unwrap();
            let st = structure::structure(&p).unwrap();
            let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
            let stage_io = io::raise(&p, &native).unwrap();
            let was = lower::TEST_HOST_WAVE32.replace(Some(true));
            let hs = with_shader_struct_lift(true, || {
                super::super::emit(&empty_container(), &native, &p, &st, &stage_io, &res)
            })
            .expect("dynamic table uniformity test must emit");
            lower::TEST_HOST_WAVE32.set(was);
            validate_if_available(&hs.dxil);
            hs.dxil
        };
        assert!(
            has_wrlf(&run_dynamic_table_case(true)),
            "Dynamic offset into mixed SRV+UAV table must retain waveReadLaneFirst"
        );
        assert!(
            !has_wrlf(&run_dynamic_table_case(false)),
            "Dynamic offset into pure-SRV table must eliminate waveReadLaneFirst"
        );
    }

    #[cfg(windows)]
    #[test]
    fn struct_lift_prunes_dead_loop_and_diamond_phis_while_keeping_live_accumulators() {
        // Loop over `s6` iterations (0..s0):
        // - `v2` is a LIVE loop-carried accumulator (`v2 = v2 + 1`), stored after the loop.
        // - `v3` and `v4` are written inside a per-lane guarded region (`v0 == 0`) inside the loop,
        //   and `v3` is ONLY read under that exact same guard (`v0 == 0`) inside the loop while
        //   `v4` is never read at all after the loop: both `v3` and `v4` loop-header PHIs are dead!
        let mut words = vec![sop1(0x03, 5, 128)]; // s_mov_b32 s5, 0
        words.extend_from_slice(&s_load_dwordx4(8, 4, 0x00));
        words.extend([
            sop1(0x03, 6, 128),     // s_mov_b32 s6, 0 (loop counter)
            vop1(0x01, 2, 128),     // v_mov_b32 v2, 0 (live accumulator)
            vop1(0x01, 3, 128),     // v_mov_b32 v3, 0 (dead across backedge)
            vop1(0x01, 4, 128),     // v_mov_b32 v4, 0 (dead across backedge)
            // --- loop header (word index 7) ---
            vopc(0xC2, 128, 0),     // v_cmp_eq_u32 vcc, 0, v0
            sop1(0x3C, 20, VCC_LO), // s_and_saveexec_b32 s20, vcc
            vop2(0x25, 3, 130, 2),  // v_add_nc_u32 v3, 2, v2 (guarded by v0==0)
            vop2(0x25, 4, 131, 3),  // v_add_nc_u32 v4, 3, v3 (reads v3 under same guard v0==0!)
            vop2(0x25, 2, 256 + 3, 2), // v_add_nc_u32 v2, v3, v2 (reads v3 under same guard v0==0!)
            sop2(0x10, EXEC_LO, EXEC_LO, 20), // s_or_b32 exec, exec, s20
            sop2(0x00, 6, 6, 129),  // s_add_u32 s6, s6, 1
            sopc(0x0A, 6, 0),       // s_cmp_lt_u32 s6, s0
            sopp_branch(0x05, -9),  // s_cbranch_scc1 header
        ]);
        words.extend_from_slice(&buffer_store_dword(2, 8));
        words.push(S_ENDPGM);

        let native = NativeProgram {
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
                rsrc2: 5 << 1,
                threads: [32, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, false, 8).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let stage_io = io::raise(&p, &native).unwrap();
        let parts = lower::Parts {
            native: &native,
            p: &p,
            st: &st,
            io: &stage_io,
            res: &res,
            inputs: Vec::new(),
            outputs: Vec::new(),
            prims: Vec::new(),
            mesh_stride: 0,
        };

        let lifted = lift::prepare(&native, &p, &st, &stage_io, &res);
        assert!(
            lifted.plan.pruned_phis.len() >= 2,
            "expected at least v3 and v4 loop-header PHIs pruned, got {:?}",
            lifted.plan.pruned_phis
        );

        // Disable post-lowering DCE (`with_shader_opt(0)`) to verify `Lower` itself never emitted
        // the pruned PHIs while keeping live loop-header PHIs (`s6`, `v2`, iteration counter).
        let off = super::super::with_shader_opt(0, || {
            with_shader_struct_lift(false, || lower::lower(&parts)).unwrap()
        });
        let on = super::super::with_shader_opt(0, || {
            with_shader_struct_lift(true, || lower::lower(&parts)).unwrap()
        });
        assert!(
            on.blocks_and_phis.1 + 2 <= off.blocks_and_phis.1,
            "pre-opt PHI count must drop by >= 2 ({:?} -> {:?})",
            off.blocks_and_phis,
            on.blocks_and_phis
        );
        // And with default optimizations (`opt::DEFAULT = 127`), DXIL validates cleanly.
        let on_opt = with_shader_struct_lift(true, || lower::lower(&parts)).unwrap();
        validate_if_available(&on_opt.dxil);
    }

    #[test]
    fn struct_lift_recovers_barrier_free_sese_condbr_and_never_branches_across_hazards() {
        // Build a program with an `s_cbranch_execz` skip region around `body_words` and test
        // `ir::without_skips` + `lift::sese_runs_in_block`.
        let make_skip_program = |body_words: &[u32], lds_dwords_rsrc2: u32| -> (
            NativeProgram,
            ir::Program,
        ) {
            let mut words = vec![sop1(0x03, 5, 128)]; // s_mov_b32 s5, 0
            words.extend_from_slice(&s_load_dwordx4(8, 4, 0x00)); // UAV buffer
            words.extend_from_slice(&s_load_dwordx8(16, 4, 0x10)); // SRV 2D image
            words.extend_from_slice(&s_load_dwordx4(24, 4, 0x30)); // Sampler
            words.extend([
                vop1(0x01, 1, 256), // v1 = v0
                vop1(0x01, 2, 256), // v2 = v0
                vop1(0x01, 4, 128), // v4 = 0
                vopc(0xC2, 128, 0), // v_cmp_eq_u32 vcc, 0, v0
                sop1(0x24, 28, VCC_LO), // s_and_saveexec_b64 s[28:29], vcc
                sopp_branch(0x08, body_words.len() as i16), // s_cbranch_execz join
            ]);
            words.extend_from_slice(body_words);
            words.push(sop2(0x11, EXEC_LO, EXEC_LO, 28)); // s_or_b64 exec, exec, s[28:29]
            words.extend_from_slice(&buffer_store_dword(4, 8));
            words.push(S_ENDPGM);

            let native = NativeProgram {
                stage: HwStage::Cs,
                wave64: true,
                vgprs: 12,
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
                used: vec![
                    UsedResource {
                        kind: ResourceType::Uav,
                        root: RootType::Table,
                        table_offset_dwords: 0,
                        lower_bound: 0,
                        stride: 0,
                        dwords: 4,
                        user_data: 4,
                        slot: 1,
                    },
                    UsedResource {
                        kind: ResourceType::Srv,
                        root: RootType::Table,
                        table_offset_dwords: 4,
                        lower_bound: 0,
                        stride: 0,
                        dwords: 8,
                        user_data: 4,
                        slot: 1,
                    },
                    UsedResource {
                        kind: ResourceType::Sampler,
                        root: RootType::Table,
                        table_offset_dwords: 12,
                        lower_bound: 0,
                        stride: 0,
                        dwords: 4,
                        user_data: 4,
                        slot: 1,
                    },
                ],
                io: StageIo::Cs(ComputeIo {
                    rsrc2: (lds_dwords_rsrc2 << 15) | (5 << 1),
                    threads: [64, 1, 1],
                }),
                code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
            };
            let p = ir::build(&native.code, true, 12).unwrap();
            (native, p)
        };

        // 1. Positive: explicit-LOD `image_sample_lz` + 4 VALU ops inside a skip is preserved
        //    as a real `s_cbranch_execz` diamond by `ir::without_skips` under `LARP_SHADER_STRUCT_LIFT=1`,
        //    AND if force-stripped (`with_force_strip_all_skips`), `lift::sese_runs_in_block`
        //    recovers it as an intra-block SESE `CondBr` run!
        let mut safe_body = Vec::new();
        safe_body.extend_from_slice(&image_sample_lz_2d(4, 1, 16, 24));
        safe_body.extend([
            vop2(0x03, 4, 256 + 4, 5), // v_add_f32 v4, v4, v5
            vop2(0x08, 4, 256 + 4, 6), // v_mul_f32 v4, v4, v6
            vop2(0x03, 4, 256 + 4, 7), // v_add_f32 v4, v4, v7
            vop2(0x08, 4, 256 + 4, 4), // v_mul_f32 v4, v4, v4
        ]);
        let (safe_native, safe_p) = make_skip_program(&safe_body, 0);
        // OFF strips the single skip (`without_skips` returns `Some` with 1 block);
        // ON keeps the barrier-free SESE skip (`without_skips` returns `None`, leaving the real branch!).
        let stripped_off = with_shader_struct_lift(false, || ir::without_skips(&safe_p, true));
        assert!(stripped_off.is_some(), "OFF strips the barrier-free skip");
        let kept_on = with_shader_struct_lift(true, || ir::without_skips(&safe_p, true));
        assert!(
            kept_on.is_none(),
            "ON preserves the barrier-free SESE skip as a real per-lane branch"
        );

        // Also test intra-block SESE `CondBr` recovery on the stripped form directly!
        let sp = stripped_off.unwrap();
        let sst = structure::structure(&sp).unwrap();
        let sres = resource::track(&sp, &safe_native.layout, safe_native.stage, Some(&sst)).unwrap();
        let sio = io::raise(&sp, &safe_native).unwrap();
        let scalar_map: HashMap<_, _> = sres.scalar.iter().copied().collect();
        let readers = lower::Readers::from_program(&sp);
        let total_runs: usize = (0..sp.blocks.len())
            .map(|b| {
                lift::sese_runs_in_block(
                    &sp,
                    &sst,
                    &sres,
                    &scalar_map,
                    &HashSet::new(),
                    &HashSet::new(),
                    None,
                    None,
                    &HashSet::new(),
                    &HashSet::new(),
                    &readers,
                    None,
                    b,
                )
                .len()
            })
            .sum();
        assert_eq!(
            total_runs,
            1,
            "intra-block SESE partitioner must recover 1 SESE run around sampleLevel + VALU"
        );
        let hs = with_shader_struct_lift(true, || {
            lower::with_stripped_skips(|| {
                super::super::emit(&empty_container(), &safe_native, &sp, &sst, &sio, &sres)
            })
        })
        .expect("SESE CondBr recovery must emit valid DXIL");
        validate_if_available(&hs.dxil);

        // With the switch off the same stripped form is lowered without the lifter: neither
        // `lift::prepare`, nor `lift::sese_runs_in_block`, nor `alike::find` (the program is
        // not one `by_hash` lists) runs. With it on, they do.
        let hits = || (lift::HITS.get(), super::super::alike::FIND_HITS.get());
        let before = hits();
        let _ = with_shader_struct_lift(false, || {
            lower::with_stripped_skips(|| {
                super::super::emit(&empty_container(), &safe_native, &sp, &sst, &sio, &sres)
            })
        });
        assert_eq!(hits(), before, "with the switch off no pass of the lifter may run");
        let _ = with_shader_struct_lift(true, || {
            lower::with_stripped_skips(|| {
                super::super::emit(&empty_container(), &safe_native, &sp, &sst, &sio, &sres)
            })
        });
        assert!(hits().0 > before.0, "control: with the switch on the lifter runs");

        // 2. Negative soundness controls: barrier, LDS op, wave intrinsic, buffer store, and
        //    implicit-LOD `image_sample` MUST NEVER be preserved by `keep_sese_skip` or included
        //    in any intra-block `sese_runs_in_block`!
        let ds_write = [0x36 << 26 | 0x0D << 18, 1 << 8 | 1]; // ds_write_b32 v1, v1
        let wave_rfl = [vop1(0x02, 6, 256 + 1)]; // v_readfirstlane_b32 s6, v1
        let store_uav = buffer_store_dword(1, 8);
        let implicit_sample = image_sample_implicit_2d(4, 1, 16, 24);
        // s28 is the old EXEC saved by the guard above; ordinary SGPR read, not EXEC.
        let saved_mask = [vop1(0x01, 4, 28), vop2(0x25, 4, 129, 4)];

        let hazards: [(&str, &[u32], u32); 6] = [
            ("s_barrier", &[S_BARRIER], 0),
            ("ds_write_b32", &ds_write, 1),
            ("v_readfirstlane_b32", &wave_rfl, 0),
            ("buffer_store_dword", &store_uav, 0),
            ("implicit_image_sample", &implicit_sample, 0),
            ("saved_mask_as_data", &saved_mask, 0),
        ];
        // Four plain VALU ops are what a kept skip and a run need at the least. Control: the
        // four ops the hazards stand between are kept as a branch, and are one run, on their
        // own, so a hazard below is not passed for want of size.
        let plain = [
            vop2(0x03, 4, 256 + 1, 2), // v_add_f32 v4, v1, v2
            vop2(0x08, 4, 256 + 4, 2), // v_mul_f32 v4, v4, v2
            vop2(0x03, 4, 256 + 4, 2), // v_add_f32 v4, v4, v2
            vop2(0x08, 4, 256 + 4, 2), // v_mul_f32 v4, v4, v2
        ];
        {
            let (pn, pp) = make_skip_program(&plain, 0);
            assert!(
                with_shader_struct_lift(true, || ir::without_skips(&pp, true)).is_none(),
                "control: four plain VALU ops behind a skip are kept as a per-lane branch"
            );
            let ps = with_shader_struct_lift(false, || ir::without_skips(&pp, true))
                .expect("OFF strips the skip");
            let pst = structure::structure(&ps).unwrap();
            let pres = resource::track(&ps, &pn.layout, pn.stage, Some(&pst)).unwrap();
            let pscalar: HashMap<_, _> = pres.scalar.iter().copied().collect();
            let preaders = lower::Readers::from_program(&ps);
            let pruns: usize = (0..ps.blocks.len())
                .map(|b| {
                    lift::sese_runs_in_block(
                        &ps,
                        &pst,
                        &pres,
                        &pscalar,
                        &HashSet::new(),
                        &HashSet::new(),
                        None,
                        None,
                        &HashSet::new(),
                        &HashSet::new(),
                        &preaders,
                        None,
                        b,
                    )
                    .len()
                })
                .sum();
            assert_eq!(pruns, 1, "control: four plain VALU ops under one guard are one run");
        }
        for (label, hazard_words, lds_rsrc) in hazards {
            // The hazard stands between two pairs of guarded VALU ops: a skip kept around it,
            // or a run that crossed it, would have the four ops it needs.
            let mut body = plain[..2].to_vec();
            body.extend_from_slice(hazard_words);
            body.extend_from_slice(&plain[2..]);
            let (hn, hp) = make_skip_program(&body, lds_rsrc);
            let mut preserved = false;
            let stripped = if label == "saved_mask_as_data" {
                let sp = with_shader_struct_lift(false, || ir::without_skips(&hp, true))
                    .expect("baseline strips the saved-mask skip");
                let st = structure::structure(&sp).unwrap();
                assert!(
                    sp.blocks.iter().flat_map(|b| &b.insts).any(|inst| {
                        inst.name() == "v_mov_b32"
                            && inst
                                .read(ir::Reg::S(28))
                                .is_some_and(|v| {
                                    st.masks.contains_key(&v) || st.highs.contains_key(&v)
                                })
                            && lower::reads_mask_as_data(&st, inst)
                    }),
                    "fixture must read a tracked saved mask as ordinary data"
                );
                preserved = with_shader_struct_lift(true, || ir::without_skips(&hp, true)).is_none();
                sp
            } else {
                with_shader_struct_lift(true, || ir::without_skips(&hp, true))
                    .unwrap_or_else(|| {
                        panic!("{label}: skip containing hazard must NOT be preserved as SESE!")
                    })
            };
            let hst = structure::structure(&stripped).unwrap();
            let hres = resource::track(&stripped, &hn.layout, hn.stage, Some(&hst)).unwrap();
            let hscalar: HashMap<_, _> = hres.scalar.iter().copied().collect();
            let hreaders = lower::Readers::from_program(&stripped);
            let hruns: usize = (0..stripped.blocks.len())
                .map(|b| {
                    lift::sese_runs_in_block(
                        &stripped,
                        &hst,
                        &hres,
                        &hscalar,
                        &HashSet::new(),
                        &HashSet::new(),
                        None,
                        None,
                        &HashSet::new(),
                        &HashSet::new(),
                        &hreaders,
                        None,
                        b,
                    )
                    .len()
                })
                .sum();
            assert_eq!(
                (preserved, hruns),
                (false, 0),
                "{label}: neither preserved skip nor intra-block SESE may cross the hazard!"
            );
        }

        // 3. The check behind the partitioner: if an instruction in a run does make a group
        //    barrier, the form fails, as only the lanes under the guard would reach it. The
        //    saved mask of the hazards stands in for one: let into the run, its read makes the
        //    two host waves of the console wave meet.
        struct Reset(Option<bool>);
        impl Drop for Reset {
            fn drop(&mut self) {
                lower::TEST_HOST_WAVE32.set(self.0);
                lift::ADMIT_MASK_READS.set(false);
            }
        }
        let _reset = Reset(lower::TEST_HOST_WAVE32.replace(Some(true)));
        let mut body = plain[..2].to_vec();
        body.extend_from_slice(&saved_mask);
        body.extend_from_slice(&plain[2..]);
        let (native, p) = make_skip_program(&body, 0);
        let p = with_shader_struct_lift(false, || ir::without_skips(&p, true)).expect("OFF strips the skip");
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();
        let lowered = |admit: bool| {
            lift::ADMIT_MASK_READS.set(admit);
            with_shader_struct_lift(true, || {
                lower::with_stripped_skips(|| {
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
                })
            })
            .map(|l| l.wave_size)
        };
        assert_eq!(
            lowered(false).ok(),
            Some(Some(32)),
            "control: with the read outside of every run the program lowers in waves of 32"
        );
        let refused = lowered(true).expect_err("a group barrier in an arm only some lanes run must fail the form");
        assert!(
            refused.to_string().contains("a meeting inside a run of instructions only some lanes take"),
            "refused for another reason: {refused}"
        );
    }

    #[test]
    fn demand_fallback_without_bdd_or_zero_budget_preserves_guarded_old_value_phi() {
        // Regression test for ROBDD fallback / node-budget exhaustion:
        // Loop header has a live PHI for `v2` (`phi(v2_init, v2_next)`). Inside the loop body,
        // `v2` is overwritten ONLY under per-lane guard `v0 == 0` (`v_mov_b32 v2, 7`), so lanes
        // with `v0 != 0` keep the PHI's old value across iterations until `buffer_store_dword v2`
        // after the loop. Even when `use_bdd == false` or `budget == 0`, the guarded overwrite
        // must NEVER treat `g_eff == None` as an unguarded kill of `v2`'s PHI!
        let mut words = vec![sop1(0x03, 5, 128)];
        words.extend_from_slice(&s_load_dwordx4(8, 4, 0x00));
        words.extend([
            sop1(0x03, 6, 128),               // s_mov_b32 s6, 0
            vop1(0x01, 2, 256),               // v_mov_b32 v2, v0 (live initial value for v0 != 0 lanes)
            // --- loop header ---
            vopc(0xC2, 128, 0),               // v_cmp_eq_u32 vcc, 0, v0
            sop1(0x3C, 20, VCC_LO),           // s_and_saveexec_b32 s20, vcc
            vop1(0x01, 2, 135),               // v_mov_b32 v2, 7 (guarded full-dword overwrite; v2 NOT an operand!)
            sop2(0x10, EXEC_LO, EXEC_LO, 20), // s_or_b32 exec, exec, s20
            sop2(0x00, 6, 6, 129),            // s_add_u32 s6, s6, 1
            sopc(0x0A, 6, 0),                 // s_cmp_lt_u32 s6, s0
            sopp_branch(0x05, -7),            // s_cbranch_scc1 header
        ]);
        words.extend_from_slice(&buffer_store_dword(2, 8));
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: false,
            vgprs: 6,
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
                rsrc2: 5 << 1,
                threads: [32, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, false, 6).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let stage_io = io::raise(&p, &native).unwrap();

        let v2_phis: Vec<_> = p
            .blocks
            .iter()
            .flat_map(|b| &b.phis)
            .filter(|phi| phi.reg == ir::Reg::V(2))
            .map(|phi| phi.value)
            .collect();
        assert!(!v2_phis.is_empty(), "fixture must contain a loop-header PHI for v2");

        for (use_bdd, budget) in [(true, 65_536), (true, 0), (false, 0)] {
            let lifted =
                lift::prepare_for_test(&native, &p, &st, &stage_io, &res, use_bdd, budget);
            for &v2_phi in &v2_phis {
                assert!(
                    !lifted.plan.pruned_phis.iter().any(|&(pv, _)| pv == v2_phi),
                    "v2 PHI {v2_phi:?} must NEVER be pruned (use_bdd={use_bdd}, budget={budget})!"
                );
            }
            assert!(
                lifted.plan.dead_old_vgpr.is_empty(),
                "v2 old value is live on v0 != 0 lanes (use_bdd={use_bdd}, budget={budget})"
            );
        }
    }

    #[test]
    fn stripped_sese_run_dead_write_read_by_dead_unguarded_inst_after_join_lowers_cleanly() {
        // Regression test: inside a stripped SESE run, `v5` is written (`v_add_f32 v5, v4, v1`)
        // alongside live `v4`, and AFTER the join (`s_or_b64 exec`), an unguarded DEAD instruction
        // (`v_add_nc_u32 v6, 1, v5`, where `v6` is never exported or stored) syntactically reads
        // `v5`. Because `v5` has zero backward demand (`!live_values.contains(&v5)`), `v5` goes
        // into `sese.internal_only` (emitting no redundant join PHI), and rebinding `v5` to
        // dominating constant `0` at `join_bb` ensures the dead `v_add_nc_u32` lowers cleanly!
        let mut words = vec![sop1(0x03, 5, 128)];
        words.extend_from_slice(&s_load_dwordx4(8, 4, 0x00)); // UAV buffer
        words.extend([
            vop1(0x01, 1, 256),               // v1 = v0
            vop1(0x01, 4, 128),               // v4 = 0 (live)
            vop1(0x01, 5, 128),               // v5 = 0 (dead)
            vopc(0xC2, 128, 0),               // v_cmp_eq_u32 vcc, 0, v0
            sop1(0x24, 28, VCC_LO),           // s_and_saveexec_b64 s[28:29], vcc
            sopp_branch(0x08, 4),             // s_cbranch_execz join (4 VALU words in body)
            vop2(0x03, 4, 256 + 4, 1),        // v_add_f32 v4, v4, v1 (live)
            vop2(0x08, 4, 256 + 4, 1),        // v_mul_f32 v4, v4, v1 (live)
            vop2(0x03, 4, 256 + 4, 1),        // v_add_f32 v4, v4, v1 (live)
            vop2(0x03, 5, 256 + 4, 1),        // v_add_f32 v5, v4, v1 (DEAD write inside SESE run!)
            sop2(0x11, EXEC_LO, EXEC_LO, 28), // join: s_or_b64 exec, exec, s[28:29]
            vop2(0x25, 6, 129, 5),            // v_add_nc_u32 v6, 1, v5 (DEAD unguarded reader after join!)
        ]);
        words.extend_from_slice(&buffer_store_dword(4, 8));
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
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
                rsrc2: 5 << 1,
                threads: [64, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, true, 8).unwrap();
        let sp = with_shader_struct_lift(false, || ir::without_skips(&p, true))
            .expect("strip skip for intra-block SESE test");
        let sst = structure::structure(&sp).unwrap();
        let sres = resource::track(&sp, &native.layout, native.stage, Some(&sst)).unwrap();
        let sio = io::raise(&sp, &native).unwrap();

        let hs = with_shader_struct_lift(true, || {
            lower::with_stripped_skips(|| {
                super::super::emit(&empty_container(), &native, &sp, &sst, &sio, &sres)
            })
        })
        .expect("dead SESE write read by dead downstream inst must lower cleanly");
        validate_if_available(&hs.dxil);
    }

    #[test]
    fn struct_lift_wave64_on_wave32_with_lds_and_smem_scalar_branch_emits_wave32() {
        // Regression test for Wave 17 refused compute PSOs on 32-lane hosts (NVIDIA):
        // A wave64 compute shader (group <= 64) with LDS, a raw memory write
        // (`has_raw_mem_writes = true`, causing `AlikeLift::smem_is_uniform` to return false),
        // and a scalar branch (`s_cbranch_scc0`) whose condition comes from `s_buffer_load_dword`
        // guarding an LDS access. `fixed.whole_blocks(st)` marks the LDS block whole-wave
        // (only a scalar branch dominates it), whereas `AlikeLift`'s `alike.all` marks it false.
        // `lower` must union `fixed.whole_blocks` with `alike.all` so `lds_ok` stays true and
        // `WaveSize(32)` is emitted instead of `WaveSize(64)` (which D3D12 refuses with
        // E_INVALIDARG on max-wave-32 devices).
        let s_buffer_load_dword = |dst: u32, base: u32, byte_off: u32| -> [u32; 2] {
            [
                0x3D << 26 | 0x08 << 18 | dst << 6 | (base >> 1),
                125 << 25 | (byte_off & 0x1F_FFFF),
            ]
        };
        let mut words = vec![sop1(0x03, 5, 128)];
        words.extend_from_slice(&s_load_dwordx4(8, 4, 0x00)); // UAV descriptor at table offset 0
        words.extend_from_slice(&s_load_dwordx4(12, 4, 0x20)); // CBV descriptor at table offset 32
        words.extend_from_slice(&s_buffer_load_dword(16, 12, 0)); // scalar load from CBV
        words.extend([
            sopc(0x01, 16, 128),              // s_cmp_lg_u32 s16, 0
            sopp_branch(0x04, 4),             // s_cbranch_scc0 skip (4 dwords: ds_write_b32 + ds_read_b32)
            0xD834_0000,                      // ds_write_b32 v0, v0
            0x0000_0000,
            0xD8D8_0000,                      // ds_read_b32 v2, v0
            0x0200_0000,
        ]);
        words.extend_from_slice(&buffer_store_dword(2, 8)); // raw memory write (`has_raw_mem_writes = true`)
        words.push(S_ENDPGM);

        let native = NativeProgram {
            stage: HwStage::Cs,
            wave64: true,
            vgprs: 4,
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
            used: vec![
                UsedResource {
                    kind: ResourceType::Uav,
                    root: RootType::Table,
                    table_offset_dwords: 0,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
                UsedResource {
                    kind: ResourceType::Cbv,
                    root: RootType::Table,
                    table_offset_dwords: 8,
                    lower_bound: 0,
                    stride: 0,
                    dwords: 4,
                    user_data: 4,
                    slot: 1,
                },
            ],
            io: StageIo::Cs(ComputeIo {
                rsrc2: (5 << 1) | (1 << 15), // 1 LDS block (512 bytes)
                threads: [64, 1, 1],
            }),
            code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
        };
        let p = ir::build(&native.code, true, 4).unwrap();
        let st = structure::structure(&p).unwrap();
        let res = resource::track(&p, &native.layout, native.stage, Some(&st)).unwrap();
        let io = io::raise(&p, &native).unwrap();

        struct ResetWave32(Option<bool>);
        impl Drop for ResetWave32 {
            fn drop(&mut self) {
                lower::TEST_HOST_WAVE32.set(self.0);
            }
        }
        let _wave32 = ResetWave32(lower::TEST_HOST_WAVE32.replace(Some(true)));
        let lowered = with_shader_struct_lift(true, || {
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
        })
        .expect("wave64-on-wave32 compute shader with LDS + SMEM scalar branch must lower");
        assert_eq!(
            lowered.wave_size,
            Some(32),
            "LARP_SHADER_STRUCT_LIFT must not regress WaveSize(32) to WaveSize(64) on 32-lane hosts"
        );
    }
}
