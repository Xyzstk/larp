//! The default translation of wide buffer loads and float instructions with opt-in fast paths (`LARP_FAST_MED3`,
//! `LARP_HOST_F32TOF16`, and `LARP_IEEE_MUL`, which no longer has one): with the switches unset,
//! each program's DXIL is the one the translator gave before they existed, byte for byte. A test
//! binary of its own, so that no other test changes the host settings while it translates.

use larp_shader::dxbc::Container;
use larp_shader::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use larp_shader::{emit, io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;

const fn vgpr(n: u16) -> u16 {
    256 + n
}

const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}

const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
    [0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1), 125 << 25]
}

const fn vop1(op: u16, vdst: u8, src0: u16) -> u32 {
    0x7E00_0000 | (vdst as u32) << 17 | (op as u32) << 9 | (src0 as u32 & 0x1FF)
}

const fn vop2(op: u8, vdst: u8, vsrc1: u8, src0: u16) -> u32 {
    (op as u32) << 25 | (vdst as u32) << 17 | (vsrc1 as u32) << 9 | (src0 as u32 & 0x1FF)
}

const fn vop3(op: u16, vdst: u8, src0: u16, src1: u16, src2: u16) -> [u32; 2] {
    [
        0x35 << 26 | (op as u32 & 0x3FF) << 16 | vdst as u32,
        (src2 as u32 & 0x1FF) << 18 | (src1 as u32 & 0x1FF) << 9 | (src0 as u32 & 0x1FF),
    ]
}

const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
    [
        0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
        0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
    ]
}

/// A console compute program in waves of 32: the 4 dwords of root constants in `s0..s3`, copied
/// to `v1..v4`, then `body`, then `v0` stored to byte 0 of a raw buffer from a table.
fn program(body: &[u32]) -> NativeProgram {
    let mut words = vec![s_mov_b32(5, 0x80)];
    words.extend_from_slice(&s_load_dwordx4(8, 4));
    for i in 0..4u8 {
        words.push(vop1(0x001, i + 1, u16::from(i)));
    }
    words.extend_from_slice(body);
    words.extend_from_slice(&buffer_store_dword(0, 8, 0));
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64: false,
        vgprs: 16,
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
    }
}

fn translate(native: &NativeProgram) -> Vec<u8> {
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, native).expect("io::raise");
    let c = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts: Vec::new(),
        raw: &[],
    };
    emit::emit(&c, native, &p, &st, &io, &res).expect("emit").dxil
}

/// Each program's DXIL with every switch unset, for a host of each kind (`LARP_HOST_FLOAT`'s fast
/// paths are NVIDIA's): its length and BLAKE3 as the translator gave them at `84fcbcaa5`, the
/// base of the fast paths, and at `cc8ecda8e`. (The multiply-adds give one program: the same
/// sum.) Wide loads use the default DXIL from 5b93652c7. A change to the translation of these programs that is meant updates the table.
#[test]
fn float_fast_paths_unset_translate_as_before_them() {
    let mut names = larp_shader::SWITCHES.iter().chain(&["LARP_HOST_FLOAT"]);
    if let Some(name) = names.find(|&&name| std::env::var_os(name).is_some()) {
        eprintln!("{name} is set, and these digests are of the default translation; skipped");
        return;
    }
    let [med3, sources] = vop3(0x157, 0, vgpr(1), vgpr(2), vgpr(3));
    // Load into s16 and up from the SRV in s[12:15] at runtime offset s0. Store the last
    // dword so the final chunk's address survives dead code elimination.
    let [desc, offset] = s_load_dwordx4(12, 4);
    let smem = |op: u32, last| {
        let mut native = program(&[desc, offset | 16, 0x3D << 26 | op << 18 | 16 << 6 | 6, 0, vop1(0x001, 0, last)]);
        native.used.push(UsedResource {
            kind: ResourceType::Srv,
            table_offset_dwords: 4,
            ..native.used[0]
        });
        native
    };
    // Inline constants: 242 is 1.0, 243 -1.0, 244 2.0.
    let programs: [(&str, NativeProgram); 12] = [
        ("v_mul_legacy_f32", program(&[vop2(0x07, 0, 2, vgpr(1))])),
        ("v_mul_legacy_f32 by 2.0", program(&[vop2(0x07, 0, 1, 244)])),
        ("v_mac_legacy_f32", program(&[vop1(0x001, 0, vgpr(3)), vop2(0x06, 0, 2, vgpr(1))])),
        ("v_mad_legacy_f32", program(&vop3(0x140, 0, vgpr(1), vgpr(2), vgpr(3)))),
        ("v_med3_f32", program(&[med3, sources])),
        ("v_med3_f32 to -1.0 and 1.0", program(&vop3(0x157, 0, vgpr(1), 243, 242))),
        // s_setreg_b32 hwreg(HW_REG_MODE, 9, 1), s3; s_nop 7: MODE.IEEE known at run time only.
        ("v_med3_f32, MODE.IEEE from s3", program(&[0xB983_0241, 0xBF80_0007, med3, sources])),
        ("v_med3_f16", program(&vop3(0x357, 0, vgpr(1), vgpr(2), vgpr(3)))),
        ("v_cvt_pkrtz_f16_f32", program(&[vop2(0x2F, 0, 2, vgpr(1))])),
        ("v_cvt_f16_f32", program(&[vop1(0x00A, 0, vgpr(1))])),
        ("s_buffer_load_dwordx8", smem(0x0B, 23)),
        ("s_buffer_load_dwordx16", smem(0x0C, 31)),
    ];
    #[rustfmt::skip]
    const EXPECTED: &[(&str, bool, usize, &str)] = &[
        ("v_mul_legacy_f32", false, 2532, "ec5ddcdb578574ea269f502ef871eb13fc270d9965e7f3f65875e21d7e84e2db"),
        ("v_mul_legacy_f32 by 2.0", false, 2532, "0c04693117d294b6f800f8d27092c6ad6abe7494aaa7ece3cc701a300eee934a"),
        ("v_mac_legacy_f32", false, 2544, "bd235d37861fefa158db9497aec86e733464d2de823a1035ca1b4c615bdd47a8"),
        ("v_mad_legacy_f32", false, 2544, "bd235d37861fefa158db9497aec86e733464d2de823a1035ca1b4c615bdd47a8"),
        ("v_med3_f32", false, 2684, "4118e727b670e25d3cd8b3d502b98d6d65a98bc538a150b1eee66105ade23bbb"),
        ("v_med3_f32 to -1.0 and 1.0", false, 2672, "78348381321122b4b64c5f6768b150ac95f789725fa0902ff4974b7bc001d707"),
        ("v_med3_f32, MODE.IEEE from s3", false, 2956, "20b5ed8f53cadab624ebb6599c5bc1c7aa7815b49e0069501cfa8e5c8f05bff7"),
        ("v_med3_f16", false, 3068, "82478bbd069675d670db4ac7ba65835b20c96ce060586287e7289bb2690db26b"),
        ("v_cvt_pkrtz_f16_f32", false, 2852, "449a52ead98ffeec56b5e794e673d3499f5d42c6ec16c3cb648552b2ee734f46"),
        ("v_cvt_f16_f32", false, 2772, "1b8f908753df9971c97c9f416b470a21b54c1f191cacd18e3039bec8a381c41b"),
        ("s_buffer_load_dwordx8", false, 2712, "6dfbb06f84bbcc4884c48341058d3df25c58ca07184c3549f5356f3eb8bc4423"),
        ("s_buffer_load_dwordx16", false, 2716, "011117f3e7f510cc25668347f4afcdf2ebccefe8c992a031b452d2434f305086"),
        ("v_mul_legacy_f32", true, 2532, "ec5ddcdb578574ea269f502ef871eb13fc270d9965e7f3f65875e21d7e84e2db"),
        ("v_mul_legacy_f32 by 2.0", true, 2532, "0c04693117d294b6f800f8d27092c6ad6abe7494aaa7ece3cc701a300eee934a"),
        ("v_mac_legacy_f32", true, 2544, "bd235d37861fefa158db9497aec86e733464d2de823a1035ca1b4c615bdd47a8"),
        ("v_mad_legacy_f32", true, 2544, "bd235d37861fefa158db9497aec86e733464d2de823a1035ca1b4c615bdd47a8"),
        ("v_med3_f32", true, 2684, "4118e727b670e25d3cd8b3d502b98d6d65a98bc538a150b1eee66105ade23bbb"),
        ("v_med3_f32 to -1.0 and 1.0", true, 2608, "b7de935adf3827213d9eb5af82fced8e18ac66b39bee834541b9609ac5f716c7"),
        ("v_med3_f32, MODE.IEEE from s3", true, 2956, "20b5ed8f53cadab624ebb6599c5bc1c7aa7815b49e0069501cfa8e5c8f05bff7"),
        ("v_med3_f16", true, 3068, "82478bbd069675d670db4ac7ba65835b20c96ce060586287e7289bb2690db26b"),
        ("v_cvt_pkrtz_f16_f32", true, 2852, "449a52ead98ffeec56b5e794e673d3499f5d42c6ec16c3cb648552b2ee734f46"),
        ("v_cvt_f16_f32", true, 2772, "1b8f908753df9971c97c9f416b470a21b54c1f191cacd18e3039bec8a381c41b"),
        ("s_buffer_load_dwordx8", true, 2712, "6dfbb06f84bbcc4884c48341058d3df25c58ca07184c3549f5356f3eb8bc4423"),
        ("s_buffer_load_dwordx16", true, 2716, "011117f3e7f510cc25668347f4afcdf2ebccefe8c992a031b452d2434f305086"),
    ];
    emit::set_host_max_wave(32);
    let mut failures = Vec::new();
    let mut expected = EXPECTED.iter();
    for nvidia in [false, true] {
        emit::set_host_nvidia(nvidia);
        for &(name, ref native) in &programs {
            let dxil = translate(native);
            let hex = blake3::hash(&dxil).to_hex();
            println!("(\"{name}\", {nvidia}, {}, \"{hex}\"),", dxil.len());
            match expected.next() {
                Some(&(want_name, want_nvidia, len, want)) if (want_name, want_nvidia) == (name, nvidia) => {
                    if dxil.len() != len || hex.as_str() != want {
                        failures.push(format!(
                            "{name}, NVIDIA {nvidia}: got len={} blake3={hex}, expected len={len} blake3={want}",
                            dxil.len()
                        ));
                    }
                }
                other => failures.push(format!("{name}, NVIDIA {nvidia}: expected {other:?}")),
            }
        }
    }
    emit::set_host_nvidia(false);
    assert!(failures.is_empty(), "DXIL drift:\n{}", failures.join("\n"));
}
