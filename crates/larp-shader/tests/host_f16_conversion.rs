//! The host's narrowing of f32 to f16 as the runtime and `larp translate` hand it to the
//! translator (`emit::set_host_f16_conversion`), seen in what a narrowing translates to. The
//! setting is process-wide: this file holds one test, alone in its process.

#[path = "page_boundaries/page_boundary_input.rs"]
mod page_boundary_input;
use larp_shader::dxbc::{Container, FourCC};
use larp_shader::emit;
use page_boundary_input::boundary_container;

/// `D3D_SHADER_REQUIRES_NATIVE_16BIT_OPS` (`d3dcommon.h`): the `SFI0` feature bit of a module
/// that runs 16-bit operations natively, as the card's own conversion to nearest even does
/// (it makes a half).
const NATIVE_16BIT_OPS: u64 = 0x4_0000;

/// A compute program that narrows root constant `s0` to a half (`v_cvt_f16_f32`) and stores
/// it at the address in s[2:3].
fn narrowing() -> Vec<u8> {
    const NULL: u32 = 125;
    let code = [
        0x7E04_1400, // v_cvt_f16_f32 v2, s0
        0x7E00_0202, // v_mov_b32 v0, s2
        0x7E02_0203, // v_mov_b32 v1, s3
        // global_store_dword v[0:1], v2, off
        0xDC00_8000 | 0x1C << 18,
        NULL << 16 | 2 << 8,
        0xBF81_0000, // s_endpgm
    ];
    boundary_container(&code, 3, 4 << 1, [1, 1, 1])
}

/// The module `container` translates to, and its `SFI0` feature bits.
fn translated(container: &[u8]) -> (Vec<u8>, u64) {
    let dxil = emit::translate(container)
        .expect("the narrowing translates")
        .dxil;
    let features = {
        let parsed = Container::parse(&dxil).expect("a DXIL container");
        let part = parsed.part(FourCC::SFI0).expect("an SFI0 part");
        u64::from_le_bytes(*part.data.first_chunk().expect("8 bytes of feature bits"))
    };
    (dxil, features)
}

#[test]
fn the_hosts_setting_decides_how_a_narrowing_translates() {
    let program = narrowing();
    let untold_read = emit::host_f16_conversion();
    let (untold, untold_features) = translated(&program);
    emit::set_host_f16_conversion(true);
    let on_read = emit::host_f16_conversion();
    let (_, on_features) = translated(&program);
    emit::set_host_f16_conversion(false);
    let off_read = emit::host_f16_conversion();
    let (off, _) = translated(&program);
    // What the translation cache's key reads (`larp-gpu` `shader_cache`), beside what the
    // lowering made of it.
    assert_eq!([untold_read, on_read, off_read], [false, true, false]);
    assert_eq!(
        untold_features & NATIVE_16BIT_OPS,
        0,
        "no host told: the forms every host takes"
    );
    assert_eq!(
        on_features & NATIVE_16BIT_OPS,
        NATIVE_16BIT_OPS,
        "the card's own conversion"
    );
    assert!(off == untold, "told off: the module of a host never told");
}
