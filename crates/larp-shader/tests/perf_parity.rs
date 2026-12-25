use std::{process::Command, time::Instant};

use larp_shader::dxbc::{Container, FourCC, Part};
use larp_shader::native::{
    ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
};
use larp_shader::{emit, io, ir, resource, structure};

const S_ENDPGM: u32 = 0xBF81_0000;
const VCC_LO: u32 = 106;
const EXEC_LO: u32 = 126;

const fn s_mov_b32(sdst: u8, src0: u8) -> u32 {
    0xBE80_0000 | (sdst as u32) << 16 | 0x03 << 8 | src0 as u32
}

const fn s_add_i32(sdst: u8, src0: u8, src1: u8) -> u32 {
    0x8000_0000 | 0x02 << 23 | (sdst as u32) << 16 | (src1 as u32) << 8 | src0 as u32
}

const fn s_cmp_lt_i32(src0: u8, src1: u8) -> u32 {
    0xBF00_0000 | 0x04 << 16 | (src1 as u32) << 8 | src0 as u32
}

const fn s_cmp_eq_u32(src0: u8, src1: u8) -> u32 {
    0xBF00_0000 | 0x06 << 16 | (src1 as u32) << 8 | src0 as u32
}

const fn s_cbranch_scc0(rel: i16) -> u32 {
    0xBF80_0000 | 0x04 << 16 | (rel as u16) as u32
}

const fn s_cbranch_scc1(rel: i16) -> u32 {
    0xBF80_0000 | 0x05 << 16 | (rel as u16) as u32
}

const fn s_cbranch_execz(rel: i16) -> u32 {
    0xBF80_0000 | 0x08 << 16 | (rel as u16) as u32
}

const fn s_and_saveexec_vcc(sdst: u32) -> u32 {
    0xBE80_0000 | sdst << 16 | 0x3C << 8 | VCC_LO
}

const fn s_or_exec(s: u32) -> u32 {
    0x8000_0000 | 0x10 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
}

const fn s_and_saveexec_vcc64(sdst: u32) -> u32 {
    0xBE80_0000 | sdst << 16 | 0x24 << 8 | VCC_LO
}

const fn s_or_exec64(s: u32) -> u32 {
    0x8000_0000 | 0x11 << 23 | EXEC_LO << 16 | s << 8 | EXEC_LO
}

const fn s_load_dwordx4(dst: u8, base: u8) -> [u32; 2] {
    [
        0x3D << 26 | 0x02 << 18 | (dst as u32) << 6 | (base as u32 >> 1),
        125 << 25,
    ]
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

const fn v_cmp_eq_v0(k: u32) -> u32 {
    0x7C00_0000 | 0xC2 << 17 | (128 + k)
}

const fn buffer_load_dword(vdata: u8, vaddr: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
    [
        0x38 << 26 | 0x0C << 18 | 1 << 12 | (byte_off as u32 & 0xFFF),
        0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8 | vaddr as u32,
    ]
}

const fn buffer_store_dword(vdata: u8, srsrc: u8, byte_off: u16) -> [u32; 2] {
    [
        0x38 << 26 | 0x1C << 18 | (byte_off as u32 & 0xFFF),
        0x80 << 24 | ((srsrc as u32 >> 2) & 0x1F) << 16 | (vdata as u32) << 8,
    ]
}

fn build_compute(body: &[u32], threads: [u32; 3], wave64: bool) -> NativeProgram {
    let mut words = vec![s_mov_b32(5, 0x80)];
    words.extend_from_slice(&s_load_dwordx4(8, 4));
    for i in 0..4u8 {
        words.push(vop1(0x001, i + 1, i as u16));
    }
    words.extend_from_slice(body);
    words.extend_from_slice(&buffer_store_dword(0, 8, 0));
    words.push(S_ENDPGM);
    NativeProgram {
        stage: HwStage::Cs,
        wave64,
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
            threads,
        }),
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    }
}

fn build_pixel(wave64: bool) -> (NativeProgram, Vec<u8>) {
    let mut words = Vec::new();
    // v_mbcnt_lo_u32_b32 v4, -1, 0
    words.extend_from_slice(&vop3(0x365, 4, 193, 128, 128));
    if wave64 {
        // v_mbcnt_hi_u32_b32 v4, -1, v4
        words.extend_from_slice(&vop3(0x366, 4, 193, 256 + 4, 128));
    }
    // v_cvt_f32_u32 v4, v4; v_mul_f32 v4, v4, 0.5; exp mrt0 v4,v4,v4,v4 done vm
    words.push(vop1(0x006, 4, 256 + 4));
    words.push(vop2(0x08, 4, 4, 240));
    words.extend_from_slice(&[0xF800_180F, 0x0404_0404, S_ENDPGM]);

    let native = NativeProgram {
        stage: HwStage::Ps,
        wave64,
        vgprs: 8,
        layout: Vec::new(),
        used: Vec::new(),
        io: StageIo::Ps {
            inputs: Vec::new(),
            input_addr: 0,
            db_shader_control: 0,
            cb_shader_mask: 0xf,
            patches: Vec::new(),
        },
        code: words.iter().flat_map(|w| w.to_le_bytes()).collect(),
    };
    let mut osg1 = Vec::new();
    osg1.extend_from_slice(&1u32.to_le_bytes()); // count
    osg1.extend_from_slice(&8u32.to_le_bytes()); // base
    osg1.extend_from_slice(&0u32.to_le_bytes()); // stream
    osg1.extend_from_slice(&40u32.to_le_bytes()); // name_at
    osg1.extend_from_slice(&0u32.to_le_bytes()); // index
    // Historical golden corpus typo: 66 is Coverage, not Target. Its bytes and
    // recorded hashes are deliberately preserved by the legacy parity test.
    osg1.extend_from_slice(&66u32.to_le_bytes());
    osg1.extend_from_slice(&3u32.to_le_bytes()); // comp = float
    osg1.extend_from_slice(&0u32.to_le_bytes()); // register
    osg1.extend_from_slice(&0xFu32.to_le_bytes()); // mask
    osg1.extend_from_slice(&0u32.to_le_bytes()); // min_prec
    osg1.extend_from_slice(b"SV_Target\0");
    (native, osg1)
}

fn translate_fixture(native: &NativeProgram, osg1: &[u8]) -> emit::HostShader {
    let p = ir::build(&native.code, native.wave64, native.vgprs).expect("ir::build");
    let st = structure::structure(&p).expect("structure");
    let res = resource::track(&p, &native.layout, native.stage, Some(&st)).expect("resource::track");
    let io = io::raise(&p, native).expect("io::raise");
    let parts = if osg1.is_empty() {
        Vec::new()
    } else {
        vec![Part {
            fourcc: FourCC::OSG1,
            offset: 0,
            data: osg1,
        }]
    };
    let c = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts,
        raw: &[],
    };
    emit::emit(&c, native, &p, &st, &io, &res).expect("emit")
}

fn fixtures() -> Vec<(&'static str, u32, NativeProgram, Vec<u8>)> {
    // 1. Wave32 loop + branch + buffer load + cndmask + VALU
    let mut cs_w32_loop = Vec::new();
    cs_w32_loop.push(s_mov_b32(12, 128)); // s12 = 0
    cs_w32_loop.push(vop1(0x001, 0, 128)); // v0 = 0
    let loop_start = cs_w32_loop.len();
    cs_w32_loop.extend_from_slice(&buffer_load_dword(5, 0, 8, 0));
    cs_w32_loop.push(vop2(0x03, 0, 5, 256 + 1)); // v_add_f32 v0, v1, v5
    cs_w32_loop.push(vop2(0x08, 0, 0, 256 + 2)); // v_mul_f32 v0, v2, v0
    cs_w32_loop.push(v_cmp_eq_v0(0));
    cs_w32_loop.push(vop2(0x01, 0, 3, 256 + 0)); // v_cndmask_b32 v0, v0, v3, vcc
    cs_w32_loop.push(s_add_i32(12, 12, 129));
    cs_w32_loop.push(s_cmp_lt_i32(12, 136));
    let rel = -((cs_w32_loop.len() - loop_start + 1) as i16);
    cs_w32_loop.push(s_cbranch_scc1(rel));

    // 2. Wave32 per-lane skip + descriptor join
    let mut cs_w32_skip = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc(20), s_cbranch_execz(2)];
    cs_w32_skip.extend_from_slice(&s_load_dwordx4(8, 4));
    cs_w32_skip.push(s_or_exec(20));
    cs_w32_skip.push(vop2(0x03, 0, 2, 256 + 1));

    // 3. Wave64 per-lane skip + descriptor join + readfirstlane
    let mut cs_w64_skip = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(2)];
    cs_w64_skip.extend_from_slice(&s_load_dwordx4(8, 4));
    cs_w64_skip.push(s_or_exec64(20));
    cs_w64_skip.extend_from_slice(&vop3(0x365, 5, 193, 128, 128));
    cs_w64_skip.extend_from_slice(&vop3(0x366, 5, 193, 256 + 5, 128));
    cs_w64_skip.push(vop2(0x25, 0, 5, 256 + 1)); // v_add_nc_u32

    // 4. Wave64 early-out -> trailing s_endpgm (tests lazy forms[1] when forms[0] succeeds)
    let mut cs_w64_early = vec![v_cmp_eq_v0(0), s_and_saveexec_vcc64(20), s_cbranch_execz(8)];
    cs_w64_early.extend_from_slice(&vop3(0x365, 5, 193, 128, 128));
    cs_w64_early.extend_from_slice(&vop3(0x366, 5, 193, 256 + 5, 128));
    cs_w64_early.push(vop2(0x03, 0, 5, 256 + 1));
    cs_w64_early.push(s_or_exec64(20));

    // 5. Large Wave32 compute (600+ insts across branches)
    let mut cs_w32_large = vec![vop1(0x001, 0, 256 + 1)];
    for k in 0..150u8 {
        let r = (k % 8) + 4;
        cs_w32_large.push(vop2(0x03, r, 1, 256 + u16::from((r + 1) % 8 + 4)));
        cs_w32_large.push(vop2(0x08, r, 2, 256 + u16::from(r)));
        cs_w32_large.push(vop2(0x1B, r, 3, 256 + u16::from(r)));
        if k % 15 == 0 {
            cs_w32_large.push(s_cmp_eq_u32(0, 128));
            cs_w32_large.push(s_cbranch_scc0(2));
            cs_w32_large.extend_from_slice(&buffer_load_dword(0, r, 8, 0));
        }
    }

    // 6. Large Wave64 compute (600+ insts with wave64 skips + cross-lane)
    let mut cs_w64_large = vec![vop1(0x001, 0, 256 + 1)];
    for k in 0..120u8 {
        let r = (k % 8) + 4;
        cs_w64_large.push(vop2(0x03, r, 1, 256 + u16::from((r + 1) % 8 + 4)));
        cs_w64_large.push(vop2(0x08, r, 2, 256 + u16::from(r)));
        if k % 20 == 0 {
            cs_w64_large.push(v_cmp_eq_v0(0));
            cs_w64_large.push(s_and_saveexec_vcc64(20));
            cs_w64_large.push(s_cbranch_execz(2));
            cs_w64_large.extend_from_slice(&buffer_load_dword(0, r, 8, 0));
            cs_w64_large.push(s_or_exec64(20));
        }
    }

    let (ps32, osg32) = build_pixel(false);
    let (ps64, osg64) = build_pixel(true);

    vec![
        ("cs_w32_loop", 32, build_compute(&cs_w32_loop, [64, 1, 1], false), Vec::new()),
        ("cs_w32_skip_join", 32, build_compute(&cs_w32_skip, [32, 1, 1], false), Vec::new()),
        ("cs_w64_skip_join_h32", 32, build_compute(&cs_w64_skip, [64, 1, 1], true), Vec::new()),
        ("cs_w64_skip_join_h64", 64, build_compute(&cs_w64_skip, [64, 1, 1], true), Vec::new()),
        ("cs_w64_early_out_h32", 32, build_compute(&cs_w64_early, [64, 1, 1], true), Vec::new()),
        ("cs_w32_large", 32, build_compute(&cs_w32_large, [64, 1, 1], false), Vec::new()),
        ("cs_w64_large_h32", 32, build_compute(&cs_w64_large, [64, 1, 1], true), Vec::new()),
        ("ps_w32_lane", 32, ps32, osg32),
        ("ps_w64_lane", 32, ps64, osg64),
    ]
}

/// The legacy byte-golden pixel fixtures contain a malformed OSG1 system value
/// (66 = Coverage despite MRT0, SV_Target and float4). Keep those exact historical
/// inputs for the golden hashes, but use the valid Target value (64) for validation.
/// Both pixel cases retain their identical wave/lane instruction sequences.
fn conformance_fixtures() -> Vec<(&'static str, u32, NativeProgram, Vec<u8>)> {
    let mut cases = fixtures();
    for (_, _, native, osg1) in &mut cases {
        if native.stage == HwStage::Ps {
            assert_eq!(osg1[20..24], 66u32.to_le_bytes());
            osg1[20..24].copy_from_slice(&64u32.to_le_bytes());
        }
    }
    cases
}

/// Check the intended target semantic as serialized, independently of the
/// translator's internal semantic mapping and before the native validator runs.
fn assert_pixel_target(c: &Container<'_>) {
    let signature = c.part(FourCC::OSG1).expect("pixel output signature").data;
    let word = |at| u32::from_le_bytes(signature[at..at + 4].try_into().unwrap());
    assert_eq!(word(0), 1, "one output signature element");
    assert_eq!(word(4), 8, "one standard signature row");
    assert_eq!(word(16), 0, "target index");
    assert_eq!(word(20), 64, "D3D_NAME_TARGET");
    assert_eq!(word(24), 3, "float32 components");
    assert_eq!(word(28), 0, "target register");
    assert_eq!(signature[32] & 15, 15, "all four components");
    assert_eq!(signature[33] & 15, 0, "all four components written");
}

// These are the translator settings supplied by the #1160 default package.
// FAST_REPLACE selects runtime replacement files, not these synthetic translations.
const CONFIGURED: [(&str, &str); 5] = [
    ("LARP_FAST_BUF_ADDR", "1"),
    ("LARP_SHADER_D2", "1"),
    ("LARP_SHADER_OPT", "1279"),
    ("LARP_USER_DATA_DENSE", "1"),
    ("LARP_USER_TABLE_WORDS", "1"),
];
const PARITY_CHILD: &str = "LARP_TEST_PERF_PARITY_CHILD";

fn parity_child(test: &str, profile: &str, configured: bool) -> String {
    // Translation switches use process-wide OnceLocks: a child, not setting
    // process environment from another parallel test, is the isolation boundary.
    let mut command = Command::new(std::env::current_exe().expect("test executable"));
    for name in larp_shader::SWITCHES {
        command.env_remove(name);
    }
    for name in ["LARP_HOST_MAX_WAVE", "LARP_MAX_WAVE", "LARP_NO_LIVE_QUADS",
        "LARP_SINGLE_RETURN", "LARP_INTEL_FORMS", "LARP_LIGHT_WAVE_FORMS",
        "LARP_COMMITTED_GUARD", "LARP_INTEL_TABLE_ATOMICS", "LARP_INTEL_LDS_WAVE_FENCE",
        "LARP_HEAP_NONUNIFORM", "LARP_FAST_REPLACE"] {
        command.env_remove(name);
    }
    if configured {
        command.envs(CONFIGURED);
    }
    let output = command
        .env(PARITY_CHILD, profile)
        .args(["--exact", test, "--nocapture", "--test-threads=1"])
        .output()
        .expect("run isolated shader parity test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    print!("{stdout}");
    eprint!("{stderr}");
    assert!(output.status.success(), "{test}/{profile}: {stderr}");
    stdout.into_owned()
}

#[test]
fn wave32_and_wave64_dxil_parity() {
    if std::env::var(PARITY_CHILD).as_deref() != Ok("golden") {
        let log = parity_child("wave32_and_wave64_dxil_parity", "golden", false);
        assert!(log.lines().any(|line| line == "PARITY_GOLDEN_COMPLETE 9"), "golden child did not run");
        return;
    }

    // The compute fixtures take their raw views through a table (a
    // RootType::Table UAV), so the t253 shift (#6328) adds one t253 load
    // per view and their DXIL grows; the pixel fixtures have no tabled raw
    // view and are unchanged. Regenerated with the t253 fix, not before it.
    // The two split wave64 fixtures include the conditional counter
    // initialization and lane-zero reservation on 32-lane hosts.
    const EXPECTED: &[(&str, usize, &str)] = &[
        ("cs_w32_loop", 2608, "cbfe74d558dc327bd4741ee6f91d80d5b6c4ef48e1deb6c0661fbfc0a70f3786"),
        ("cs_w32_skip_join", 2892, "8265415e8fff082b685a277b176c26ea7b23fabfc84c8e6cf41644154941a396"),
        ("cs_w64_skip_join_h32", 2940, "d4d90809338ed9a33f432f1d7509907a36132f9dba59bf57718ccf9e89a48778"),
        ("cs_w64_skip_join_h64", 2876, "d3f8f85e94c7e2b4aec63c46eed49679fa1f35f08b922639bbf88cbf825a5ff6"),
        ("cs_w64_early_out_h32", 2916, "5371e91557a986fc3b396afe682c23b259a67e2f67c6b41fd1cf2d192b443ad1"),
        ("cs_w32_large", 5300, "3973e97b70d6e127919a0e5394c6a36e1c1beb3c434bfde56d6aeb6eb9145d47"),
        ("cs_w64_large_h32", 3920, "5c1bcfe406a4ea8b1c47a5e7deb6a321c10b7d2a35d77eac17fe79d249a9253d"),
        ("ps_w32_lane", 1490, "cf05ef3807229852d1c12e720467ebf4c373add6c2691b7430f4629733faf84d"),
        ("ps_w64_lane", 1498, "b150d01cc63218a0db163038fd252741129f49c991ec751ff7f482e2f9f6064b"),
    ];
    let mut failures = Vec::new();
    let cases = fixtures();
    assert_eq!(cases.len(), EXPECTED.len(), "golden corpus size");
    for ((name, host_wave, native, osg1), &(exp_name, exp_len, exp_hash)) in
        cases.into_iter().zip(EXPECTED)
    {
        assert_eq!(name, exp_name);
        emit::set_host_max_wave(host_wave);
        let shader = translate_fixture(&native, &osg1);
        let hash = blake3::hash(&shader.dxil);
        let hex = hash.to_hex();
        println!("PARITY {name}: len={} blake3={hex}", shader.dxil.len());
        if shader.dxil.len() != exp_len || hex.as_str() != exp_hash {
            failures.push(format!(
                "{name}: got len={} blake3={hex}, expected len={exp_len} blake3={exp_hash}",
                shader.dxil.len()
            ));
        }
    }
    assert!(failures.is_empty(), "DXIL drift:\n{}", failures.join("\n"));
    println!("PARITY_GOLDEN_COMPLETE {}", EXPECTED.len());
}

/// Byte drift under the configured shader options is not semantic parity.
/// Keep the historic golden test strict; compare each configured mode against
/// its own baseline, require deterministic output and structurally valid DXIL.
/// GPU execution/visual evidence belongs to independent semantic fixtures.
#[test]
fn configured_wave32_and_wave64_dxil_conformance() {
    use larp_shader::{dxil::DxilProgram, emit::validator::Validator};
    const PROFILES: [&str; 4] = ["generic", "generic16", "nvidia", "nvidia16"];
    let profile = std::env::var(PARITY_CHILD).unwrap_or_default();
    if profile.is_empty() {
        for host in PROFILES {
            let baseline = parity_child(
                "configured_wave32_and_wave64_dxil_conformance", &format!("{host}-base"), false,
            );
            let configured = parity_child(
                "configured_wave32_and_wave64_dxil_conformance", &format!("{host}-fast"), true,
            );
            let records = |log: &str| {
                let mut out = Vec::new();
                for line in log.lines() {
                    if let Some(record) = line.strip_prefix("CONFIGURED_DXIL ") {
                        let fields: Vec<_> = record.split_ascii_whitespace().collect();
                        assert_eq!(fields.len(), 3, "{record}");
                        assert_eq!(fields[2].len(), 64, "{record}");
                        out.push((fields[0].to_owned(), fields[1].parse::<usize>().unwrap(), fields[2].to_owned()));
                    }
                }
                assert_eq!(out.len(), fixtures().len(), "incomplete child corpus");
                let validated = log.lines()
                    .find_map(|line| line.strip_prefix("CONFIGURED_DXIL_VALIDATED "))
                    .expect("child validation count")
                    .parse::<usize>().expect("validation count");
                assert!(validated == 0 || validated == out.len(), "incomplete validation");
                out
            };
            let (baseline, configured) = (records(&baseline), records(&configured));
            let mut changed = 0;
            let mut max_delta = 0;
            for (base, fast) in baseline.iter().zip(&configured) {
                assert_eq!(base.0, fast.0);
                changed += usize::from(base != fast);
                max_delta = max_delta.max(base.1.abs_diff(fast.1));
            }
            println!("CONFIGURED_DXIL_SUMMARY {host}: {changed}/{} changed, max byte delta {max_delta}; no new translation failure", baseline.len());
        }
        return;
    }

    let (host, configured) = profile
        .strip_suffix("-fast")
        .map(|host| (host, true))
        .or_else(|| profile.strip_suffix("-base").map(|host| (host, false)))
        .expect("test child profile");
    assert!(PROFILES.contains(&host), "{host}");
    let nvidia = host.starts_with("nvidia");
    let native16 = host.ends_with("16");
    emit::set_host_nvidia(nvidia);
    emit::set_host_native16(native16);
    assert_eq!(emit::fast_buf_addr(), configured && nvidia);
    assert_eq!(emit::shader_d2(), configured);
    assert_eq!(emit::shader_opt(), if configured { 1279 } else { 127 });
    assert_eq!(emit::user_data_dense(), configured);
    assert_eq!(emit::user_data_layout(), (configured, configured));
    assert_eq!(emit::native_f16(), configured && native16);

    // Reuse the repository's conformance requirement policy. A missing
    // validator is explicit, never represented as a native validation pass.
    println!("CONFIGURED_DXIL_PROFILE {profile}");
    let required = larp_core::switch::exact_on("DXIL_CONFORMANCE_REQUIRED", "1");
    let mut validator = Validator::default_path().filter(|_| cfg!(windows)).map(|path| {
        println!("CONFIGURED_DXIL_VALIDATOR {}", path.display());
        Validator::load(Some(&path)).expect("load configured DXIL validator")
    });
    if validator.is_none() {
        assert!(!required, "DXIL conformance required but validator unavailable");
        eprintln!("CONFIGURED_DXIL_VALIDATOR unavailable; only container checks executed");
    }
    for (name, host_wave, native, osg1) in conformance_fixtures() {
        emit::set_host_max_wave(host_wave);
        let shader = translate_fixture(&native, &osg1);
        assert_eq!(shader.stage, native.stage, "{name}");
        let container = Container::parse(&shader.dxil).expect("DXBC container");
        let program = DxilProgram::parse(container.part(FourCC::DXIL).expect("DXIL part").data)
            .expect("DXIL program");
        assert!(program.is_standard_layout(), "{name}");
        if native.stage == HwStage::Ps {
            assert_pixel_target(&container);
        }
        let hash = blake3::hash(&shader.dxil).to_hex();
        let repeated = translate_fixture(&native, &osg1);
        assert_eq!(shader, repeated, "nondeterministic output: {name}");
        if let Some(validator) = &mut validator {
            let mut bytes = shader.dxil.clone();
            validator.validate(&mut bytes).unwrap_or_else(|e| panic!("{profile}/{name}: {e}"));
        }
        println!("CONFIGURED_DXIL {name} {} {hash}", shader.dxil.len());
    }
    println!("CONFIGURED_DXIL_VALIDATED {}", if validator.is_some() { fixtures().len() } else { 0 });
}

#[test]
#[ignore = "benchmark"]
fn benchmark_end_to_end_wave32_and_wave64() {
    let cases = fixtures();
    let iters = 80usize;
    let t0 = Instant::now();
    let mut total_bytes = 0usize;
    for _ in 0..iters {
        for (_, host_wave, native, osg1) in &cases {
            emit::set_host_max_wave(*host_wave);
            let shader = std::hint::black_box(translate_fixture(native, osg1));
            total_bytes += shader.dxil.len();
        }
    }
    let dt = t0.elapsed();
    println!(
        "END_TO_END ({iters} x {} shaders): {:.2} ms ({:.2} us/shader, {total_bytes} bytes)",
        cases.len(),
        dt.as_secs_f64() * 1e3,
        dt.as_secs_f64() * 1e6 / (iters * cases.len()) as f64,
    );
}
