//! Validate a translated precision probe and independent DXC reference shapes.
//! The latter exercise the container reader and validator, without assuming
//! that the native translator implements each of these instruction sequences.

use larp_shader::{
    dxbc::{Container, FourCC},
    dxil::DxilProgram,
    emit::{self, validator::Validator},
    native::{
        ComputeIo, HwStage, NativeProgram, ResourceType, RootParam, RootType, StageIo, UsedResource,
    },
};
use std::{fs, path::PathBuf, process::Command};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        for name in ["probe.hlsl", "probe.dxil"] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

fn find_dxc(validator_path: &std::path::Path) -> Option<PathBuf> {
    let adjacent = validator_path.with_file_name("dxc.exe");
    if adjacent.is_file() {
        return Some(adjacent);
    }
    if let Some(named) = std::env::var_os("DXC").filter(|v| !v.is_empty()) {
        let candidate = PathBuf::from(named);
        if candidate.is_file()
            || Command::new(&candidate)
                .arg("--version")
                .output()
                .is_ok_and(|out| out.status.success())
        {
            return Some(candidate);
        }
    }
    Command::new("dxc")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success())
        .then(|| PathBuf::from("dxc"))
}

fn conformance_required() -> bool {
    larp_core::switch::exact_on("DXIL_CONFORMANCE_REQUIRED", "1")
}

fn unavailable(name: &str, reason: &str, required: bool) {
    if required {
        panic!("DXIL conformance is required but {reason}");
    }
    // To stderr itself: the harness keeps what `eprintln!` says in a test that passes.
    let line = format!("DXIL CONFORMANCE SKIPPED in {name}: {reason}\n");
    let _ = std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes());
}

fn listing(name: &str, native: Option<Vec<u8>>) -> Option<String> {
    let required = conformance_required();
    let Some(path) = Validator::default_path().filter(|_| cfg!(windows)) else {
        unavailable(
            name,
            "the x64 Windows DXIL validator is unavailable",
            required,
        );
        return None;
    };
    let mut validator = Validator::load(Some(&path)).expect("load configured DXIL validator");
    let dxc = find_dxc(&path);
    if native.is_none() && dxc.is_none() {
        unavailable(
            name,
            "dxc.exe is unavailable for reference compilation",
            required,
        );
        return None;
    }
    let mut scratch = None;
    let mut bytes = match native {
        Some(bytes) => bytes,
        None => {
            let dxc = dxc.as_ref().expect("dxc checked for reference shader");
            let dir = std::env::temp_dir().join(format!("dxil-{name}-{}", std::process::id()));
            fs::create_dir(&dir).expect("create isolated shader directory");
            let s = scratch.insert(Scratch(dir));
            let obj = s.0.join("probe.dxil");
            let src = s.0.join("probe.hlsl");
            fs::write(&src, REFERENCE).expect("write reference shader");
            let out = Command::new(dxc)
                .args(["-T", "cs_6_6", "-Vd", "-Fo"])
                .arg(&obj)
                .arg(src)
                .output()
                .expect("run dxc");
            assert!(
                out.status.success(),
                "compile: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            fs::read(&obj).expect("read reference DXIL")
        }
    };
    let container = Container::parse(&bytes).expect("DXBC container");
    let program = DxilProgram::parse(container.part(FourCC::DXIL).expect("DXIL part").data)
        .expect("DXIL program");
    assert!(program.is_standard_layout());
    validator.validate(&mut bytes).expect("validate DXIL");
    let Some(dxc) = dxc else {
        unavailable(name, "dxc.exe is unavailable for disassembly", required);
        return None;
    };
    let s = scratch.get_or_insert_with(|| {
        let dir = std::env::temp_dir().join(format!("dxil-{name}-{}", std::process::id()));
        fs::create_dir(&dir).expect("create isolated shader directory");
        Scratch(dir)
    });
    let obj = s.0.join("probe.dxil");
    fs::write(&obj, bytes).expect("write signed DXIL");
    let out = Command::new(dxc)
        .arg("-dumpbin")
        .arg(obj)
        .output()
        .expect("run disassembler");
    assert!(
        out.status.success(),
        "disassemble: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Some(String::from_utf8(out.stdout).expect("DXIL listing"))
}

#[test]
fn widened_half_products_keep_float_precision() {
    // Four distinct half inputs, two float products and their sum. The
    // dot2AddHalf entries in bitcode/opt.rs classify existing calls for
    // optimization. They do not authorize a lower precision contraction.
    let words: [u32; 13] = [
        0xbe85_0380,
        0xf408_0202,
        0xfa00_0000, // load buffer descriptor into s8..11
        0x7e02_1600,
        0x7e04_1601,
        0x7e06_1602,
        0x7e08_1603, // convert s0..3 to float
        0x1002_0501,
        0x1006_0903,
        0x0600_0701, // v1*v2 + v3*v4
        0xe070_0000,
        0x8002_0000,
        0xbf81_0000,
    ];
    let native = NativeProgram {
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
        code: words.into_iter().flat_map(u32::to_le_bytes).collect(),
    };
    let container = Container {
        digest: [0; 16],
        version: (0, 0),
        size: 0,
        parts: vec![],
        raw: &[],
    };
    let (shader, _) = emit::translate_native(&container, 0, &native, false, false)
        .expect("translate half products");
    // The writer encodes symbol bytes as VBR6, at arbitrary bit offsets.
    // Check an expected symbol too so a format change cannot pass silently
    // on hosts without the disassembler.
    let bits = |byte: u8| (0..8).map(move |bit| (byte >> bit) & 1);
    let stream: Vec<_> = shader.dxil.iter().copied().flat_map(bits).collect();
    let has_symbol = |name: &str| {
        let pattern: Vec<_> = name
            .bytes()
            .flat_map(|b| {
                // Printable ASCII uses two groups of five data bits.
                bits((b & 31) | 32).take(6).chain(bits(b >> 5).take(6))
            })
            .collect();
        stream
            .windows(pattern.len())
            .any(|window| window == pattern)
    };
    assert!(has_symbol("dx.op.cbufferLoadLegacy"));
    assert!(!has_symbol("dx.op.dot2AddHalf"));
    let Some(ir) = listing("precision", Some(shader.dxil)) else {
        return;
    };
    assert!(!ir.contains("dot2AddHalf"), "{ir}");
    assert_eq!(ir.matches("fmul ").count(), 2, "{ir}");
    assert!(ir.contains("fadd "), "{ir}");
}

const REFERENCE: &str = r#"
cbuffer Inputs { uint4 w; }
RWByteAddressBuffer output;
[numthreads(64,1,1)]
void main(uint i : SV_GroupIndex) {
  uint64_t a = (uint64_t(w.y)<<32) | w.x;
  uint64_t b = (uint64_t(w.z)<<32) | w.y;
  output.Store(i*32, a < b);
  double d = asdouble(w.x,w.y) + asdouble(w.y,w.z);
  output.Store<double>(i*32+8,d);
  int64_t s = -(int64_t)(i < w.w);
  output.Store<int64_t>(i*32+16,s);
  uint x;
  [branch] switch(i & 3) {
    case 0: x = WaveReadLaneFirst(i); break;
    case 1: x = w.x; break;
    case 2: x = w.y; break;
    default: x = w.z;
  }
  output.Store(i*32+24,x);
}
"#;

fn reference() -> Option<&'static str> {
    static IR: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    IR.get_or_init(|| listing("reference", None)).as_deref()
}

#[test]
fn overlapping_double_cbv_pairs() {
    let Some(ir) = reference() else {
        return;
    };
    let makes: Vec<_> = ir
        .lines()
        .filter_map(|line| line.split_once("call double @dx.op.makeDouble.f64(i32 101, i32 "))
        .map(|(_, args)| {
            args.split_once(')')
                .unwrap()
                .0
                .split_once(", i32 ")
                .unwrap()
        })
        .collect();
    assert_eq!(makes.len(), 2, "{ir}");
    assert_eq!(makes[0].1, makes[1].0, "shared CBV DWORD");
    assert_ne!(makes[0].0, makes[1].1);
}

#[test]
fn i64_compare_shares_middle_word() {
    let Some(ir) = reference() else { return };
    // Follow the compare back through the two packs. The high word of
    // the left operand must also supply the low word of the right.
    let operands = |op: &str| {
        ir.lines()
            .find_map(|line| line.split_once(op).map(|(_, args)| args))
            .unwrap_or_else(|| panic!("missing {op} in {ir}"))
    };
    let (a, b) = operands("icmp ult i64 ")
        .split_once(", ")
        .expect("compare operands");
    let (high, low) = operands(&format!("{a} = or i64 "))
        .split_once(", ")
        .expect("first pair");
    let (other, shared) = operands(&format!("{b} = or i64 "))
        .split_once(", ")
        .expect("second pair");
    assert_ne!(high, other);
    assert_ne!(low, shared);
    assert_eq!(
        operands(&format!("{high} = shl nuw i64 ")),
        format!("{shared}, 32")
    );
}

#[test]
fn sign_extend_predicate_to_i64() {
    let Some(ir) = reference() else { return };
    assert!(
        ir.lines()
            .any(|l| l.contains("sext i1 ") && l.ends_with(" to i64")),
        "{ir}"
    );
}

#[test]
fn first_lane_read_inside_divergent_switch() {
    let Some(ir) = reference() else { return };
    let switch = ir.split_once("switch i32 ").expect("divergent switch").1;
    let first = switch
        .split_once("; <label>:")
        .expect("first case")
        .1
        .split_once("br label")
        .expect("case terminator")
        .0;
    assert!(
        first.contains("call i32 @dx.op.waveReadLaneFirst.i32"),
        "{ir}"
    );
}

#[test]
#[should_panic(expected = "DXIL conformance is required")]
fn required_mode_rejects_a_missing_validator() {
    unavailable(
        "test",
        "the x64 Windows DXIL validator is unavailable",
        true,
    );
}

#[test]
#[should_panic(expected = "DXIL conformance is required")]
fn required_mode_rejects_a_missing_dxc() {
    unavailable(
        "test",
        "dxc.exe is unavailable for reference compilation",
        true,
    );
}

#[test]
fn optional_mode_keeps_missing_tools_as_a_skip() {
    unavailable(
        "test",
        "dxc.exe is unavailable for reference compilation",
        false,
    );
}
