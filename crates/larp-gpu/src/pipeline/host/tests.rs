use std::cell::{Cell, RefCell};

use windows::Win32::Foundation::{E_ABORT, E_INVALIDARG, E_OUTOFMEMORY};
use windows::Win32::Graphics::Dxgi::DXGI_ERROR_DEVICE_REMOVED;

use super::{Fallback, GraphicsState, with_rect_fallback};

/// A state with one input element per record: `[semantic_index, format,
/// input_slot, aligned_byte_offset, input_slot_class, instance_data_step_rate]`.
fn state_with(fields: &[[u32; 6]]) -> GraphicsState {
    let names: Vec<_> = fields
        .iter()
        .map(|f| std::ffi::CString::new(format!("SEM{}", f[0])).unwrap())
        .collect();
    let mut graphics = GraphicsState::default();
    graphics.set_input_layout(names, fields.iter().copied());
    graphics
}

const PER_VERTEX: u32 = 0;

#[test]
fn elements_keeps_the_offsets_of_valid_records() {
    // A 4-byte format at offset 16, then an appended 4-byte element: the
    // offsets the pre-fix code produced must be the ones it still produces.
    let graphics = state_with(&[
        [0, 41, 0, 16, PER_VERTEX, 0],
        [1, 41, 0, u32::MAX, PER_VERTEX, 0],
    ]);
    let elements = graphics.elements();
    assert_eq!(elements.len(), 2);
    assert_eq!(elements[0].offset, 16);
    assert_eq!(elements[1].offset, 20);
    assert_eq!(elements[0].slot, 0);
    assert_eq!(elements[1].slot, 0);
}

#[test]
fn elements_saturates_the_running_offset_near_u32_max() {
    // A record with AlignedByteOffset = u32::MAX - 1 and a 4-byte format,
    // then an appended element: pre-fix the running offset panicked in
    // debug and wrapped to 2 in release, so the appended element read
    // offset 2; it must now saturate at u32::MAX.
    let graphics = state_with(&[
        [0, 41, 0, u32::MAX - 1, PER_VERTEX, 0],
        [1, 41, 0, u32::MAX, PER_VERTEX, 0],
    ]);
    let elements = graphics.elements();
    assert_eq!(elements.len(), 2);
    assert_eq!(elements[0].offset, u32::MAX - 1);
    assert_eq!(elements[1].offset, u32::MAX);
}

/// What a creation does: made, refused by the host, or passed over
/// because its blob is on disk (`super::super::blobs::unless_on_disk`).
#[derive(Clone, Copy)]
enum Outcome {
    Made,
    Refused,
    OutOfMemory,
    DeviceRemoved,
    PassedOver,
}

/// Runs [`with_rect_fallback`] with creations that end as `outcomes`, in
/// order; returns how it ended, the stages asked for, and the retries.
fn run(gs: bool, outcomes: &[Outcome]) -> (Fallback<u32>, Vec<bool>, u32) {
    // Like `super::super::blobs::passed_over`: about the last creation.
    let passed = Cell::new(false);
    let asked = RefCell::new(Vec::new());
    let retries = Cell::new(0);
    let made = with_rect_fallback(
        gs,
        |with_gs| {
            let mut asked = asked.borrow_mut();
            let outcome = outcomes[asked.len()];
            asked.push(with_gs);
            passed.set(matches!(outcome, Outcome::PassedOver));
            match outcome {
                Outcome::Made => Ok(7),
                Outcome::Refused => Err(E_INVALIDARG.into()),
                Outcome::OutOfMemory => Err(E_OUTOFMEMORY.into()),
                Outcome::DeviceRemoved => Err(DXGI_ERROR_DEVICE_REMOVED.into()),
                Outcome::PassedOver => Err(E_ABORT.into()),
            }
        },
        || passed.get(),
        || retries.set(retries.get() + 1),
    );
    (made, asked.into_inner(), retries.get())
}

#[test]
fn the_fallback_without_the_geometry_stage_passed_over_is_not_refused() {
    // The geometry stage refused, the pipeline without it on disk: a warm
    // start, nothing for the host to refuse.
    let (made, asked, retries) = run(true, &[Outcome::Refused, Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(retries, 1);
}

#[test]
fn a_pipeline_passed_over_with_the_geometry_stage_is_not_tried_without_it() {
    let (made, asked, retries) = run(true, &[Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn a_geometry_stage_the_host_refuses_falls_back_without_it() {
    let (made, asked, retries) = run(true, &[Outcome::Refused, Outcome::Made]);
    assert!(matches!(made, Fallback::Made(7, false)), "{made:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(retries, 1);
}

#[test]
fn device_loss_never_drops_the_geometry_stage_to_retry() {
    let (made, asked, retries) = run(true, &[Outcome::DeviceRemoved, Outcome::Made]);
    assert!(matches!(made, Fallback::Refused(e) if e.code() == DXGI_ERROR_DEVICE_REMOVED));
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn rectangle_oom_keeps_the_existing_fallback() {
    let (made, asked, retries) = run(true, &[Outcome::OutOfMemory, Outcome::Made]);
    assert!(matches!(made, Fallback::Made(7, false)), "{made:?}");
    assert_eq!(asked, [true, false]);
    assert_eq!(retries, 1);
}

#[test]
fn refused_with_and_without_the_geometry_stage_is_refused() {
    let (made, asked, _) = run(true, &[Outcome::Refused, Outcome::Refused]);
    assert!(
        matches!(made, Fallback::Refused(ref e) if e.code() == E_INVALIDARG),
        "{made:?}"
    );
    assert_eq!(asked, [true, false]);
}

#[test]
fn a_pipeline_made_with_the_geometry_stage_keeps_it() {
    let (made, asked, retries) = run(true, &[Outcome::Made]);
    assert!(matches!(made, Fallback::Made(7, true)), "{made:?}");
    assert_eq!(asked, [true]);
    assert_eq!(retries, 0);
}

#[test]
fn without_a_geometry_stage_a_refusal_is_not_retried() {
    let (made, asked, retries) = run(false, &[Outcome::Refused]);
    assert!(matches!(made, Fallback::Refused(_)), "{made:?}");
    assert_eq!(asked, [false]);
    assert_eq!(retries, 0);
    let (made, ..) = run(false, &[Outcome::PassedOver]);
    assert!(matches!(made, Fallback::PassedOver), "{made:?}");
}

#[test]
fn amd_root_optimizations_stay_off_for_non_amd() {
    assert!(!super::constants_first(false));
    assert!(!super::deny_unused_stages(false));
}

#[test]
fn denied_stages_deny_absent_graphics_stages_and_keep_geometry() {
    use windows::Win32::Graphics::Direct3D12::*;

    let always_denied = D3D12_ROOT_SIGNATURE_FLAG_DENY_HULL_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_DOMAIN_SHADER_ROOT_ACCESS
        | D3D12_ROOT_SIGNATURE_FLAG_DENY_AMPLIFICATION_SHADER_ROOT_ACCESS;

    let vs_ps = super::denied_stages(&[D3D12_SHADER_VISIBILITY_VERTEX, D3D12_SHADER_VISIBILITY_PIXEL]);
    assert_eq!(
        vs_ps,
        always_denied | D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS
    );
    assert_eq!(vs_ps & D3D12_ROOT_SIGNATURE_FLAG_DENY_GEOMETRY_SHADER_ROOT_ACCESS, D3D12_ROOT_SIGNATURE_FLAG_NONE);

    let ms_ps = super::denied_stages(&[D3D12_SHADER_VISIBILITY_MESH, D3D12_SHADER_VISIBILITY_PIXEL]);
    assert_eq!(
        ms_ps,
        always_denied | D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS
    );

    let vs_only = super::denied_stages(&[D3D12_SHADER_VISIBILITY_VERTEX]);
    assert_eq!(
        vs_only,
        always_denied
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_MESH_SHADER_ROOT_ACCESS
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS
    );

    let ms_only = super::denied_stages(&[D3D12_SHADER_VISIBILITY_MESH]);
    assert_eq!(
        ms_only,
        always_denied
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_VERTEX_SHADER_ROOT_ACCESS
            | D3D12_ROOT_SIGNATURE_FLAG_DENY_PIXEL_SHADER_ROOT_ACCESS
    );
}

#[test]
fn root_cost_counts_constants_tables_and_views_per_stage() {
    use windows::Win32::Graphics::Direct3D12::*;

    let range = D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE,
        OffsetInDescriptorsFromTableStart: 0,
    };
    let params = [
        // 4 dwords for VS
        super::user_data_param(4, D3D12_SHADER_VISIBILITY_VERTEX),
        // 2 dwords (root SRV) for VS
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_VERTEX,
        },
        // 6 dwords for PS
        super::user_data_param(6, D3D12_SHADER_VISIBILITY_PIXEL),
        // 1 dword (descriptor table) for PS
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: &range,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_PIXEL,
        },
        // 2 dwords (root CBV) visible to ALL
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 1,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    // Total = 4 + 2 + 6 + 1 + 2 = 15.
    // Max stage = ALL (2) + max(VS=6, PS=7) = 9.
    assert_eq!(super::root_cost(&params), (15, 9));
}

#[test]
fn descriptor_ranges_are_bound_after_vector_growth() {
    use windows::Win32::Graphics::Direct3D12::*;

    let range = |slot| D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: slot,
        RegisterSpace: 0,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE,
        OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
    };
    let table = |visibility| D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                NumDescriptorRanges: 1,
                pDescriptorRanges: std::ptr::null(),
            },
        },
        ShaderVisibility: visibility,
    };

    // Force a vector reallocation before binding any pointers.
    let mut ranges = Vec::with_capacity(1);
    ranges.push(range(2));
    ranges.push(range(5));
    ranges.push(range(7));
    let mut params = vec![
        table(D3D12_SHADER_VISIBILITY_ALL),
        super::user_data_param(4, D3D12_SHADER_VISIBILITY_VERTEX),
        table(D3D12_SHADER_VISIBILITY_PIXEL),
        table(D3D12_SHADER_VISIBILITY_MESH),
    ];

    assert!(super::bind_descriptor_ranges(&mut params, &ranges));
    for (param_index, range_index, slot) in [(0, 0, 2), (2, 1, 5), (3, 2, 7)] {
        // SAFETY: the parameter type is a descriptor table.
        let table = unsafe { params[param_index].Anonymous.DescriptorTable };
        assert_eq!(table.NumDescriptorRanges, 1);
        assert_eq!(table.pDescriptorRanges, &ranges[range_index] as *const _);
        // SAFETY: the pointer was bound to this live range vector above.
        assert_eq!(
            unsafe { (*table.pDescriptorRanges).BaseShaderRegister },
            slot
        );
    }

    let mut missing = [table(D3D12_SHADER_VISIBILITY_ALL)];
    assert!(!super::bind_descriptor_ranges(&mut missing, &[]));
    let mut extra = [super::user_data_param(4, D3D12_SHADER_VISIBILITY_ALL)];
    assert!(!super::bind_descriptor_ranges(&mut extra, &ranges[..1]));
}

/// Microbenchmark for per-range Box storage versus one contiguous range array.
/// Run with cargo test --release --locked -p larp-gpu --lib pipeline::host::tests::descriptor_range_storage_throughput -- --ignored --nocapture.
#[test]
#[ignore = "microbenchmark; compare per-range allocations with contiguous storage"]
fn descriptor_range_storage_throughput() {
    use std::hint::black_box;
    use std::time::Instant;
    use windows::Win32::Graphics::Direct3D12::*;

    let range = |slot| D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: slot,
        RegisterSpace: 0,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_NONE,
        OffsetInDescriptorsFromTableStart: D3D12_DESCRIPTOR_RANGE_OFFSET_APPEND,
    };
    let table = |pointer| D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                NumDescriptorRanges: 1,
                pDescriptorRanges: pointer,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };

    const ITERATIONS: usize = 20_000;
    for count in [1usize, 4, 8, 16, 32] {
        let start = Instant::now();
        for _ in 0..ITERATIONS {
            let mut ranges: Vec<Box<D3D12_DESCRIPTOR_RANGE1>> = Vec::new();
            let mut params = Vec::with_capacity(count);
            for slot in 0..count {
                ranges.push(Box::new(range(slot as u32)));
                let pointer = &**ranges.last().expect("just pushed") as *const _;
                params.push(table(pointer));
            }
            black_box((ranges, params));
        }
        let boxed_ns = start.elapsed().as_nanos() / ITERATIONS as u128;

        let start = Instant::now();
        for _ in 0..ITERATIONS {
            let mut ranges = Vec::new();
            let mut params = Vec::with_capacity(count);
            for slot in 0..count {
                ranges.push(range(slot as u32));
                params.push(table(std::ptr::null()));
            }
            assert!(super::bind_descriptor_ranges(&mut params, &ranges));
            black_box((ranges, params));
        }
        let contiguous_ns = start.elapsed().as_nanos() / ITERATIONS as u128;
        println!(
            "{count} ranges: boxed={boxed_ns} ns/build ({count} Box allocations); contiguous={contiguous_ns} ns/build (growing range Vec)"
        );
    }
}

#[test]
fn user_data_param_targets_user_data_space_b0_with_stage_visibility() {
    use windows::Win32::Graphics::Direct3D12::*;

    let p = super::user_data_param(8, D3D12_SHADER_VISIBILITY_PIXEL);
    assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS);
    assert_eq!(p.ShaderVisibility, D3D12_SHADER_VISIBILITY_PIXEL);
    // SAFETY: `ParameterType` is `32BIT_CONSTANTS`.
    let c = unsafe { p.Anonymous.Constants };
    assert_eq!(c.ShaderRegister, 0);
    assert_eq!(c.RegisterSpace, larp_shader::emit::USER_DATA_SPACE);
    assert_eq!(c.Num32BitValues, 8);
}

#[test]
fn hoisted_user_data_takes_the_first_root_indices_in_stage_order() {
    use windows::Win32::Graphics::Direct3D12::*;

    let mut params = Vec::new();
    let at = super::hoist_user_data(
        &mut params,
        &[(4, D3D12_SHADER_VISIBILITY_VERTEX), (0, D3D12_SHADER_VISIBILITY_PIXEL), (6, D3D12_SHADER_VISIBILITY_PIXEL)],
    );
    assert_eq!(at, [Some((0, 4)), None, Some((1, 6))]);
    assert_eq!(params.len(), 2);
    for (p, (dwords, visibility)) in params.iter().zip([(4, D3D12_SHADER_VISIBILITY_VERTEX), (6, D3D12_SHADER_VISIBILITY_PIXEL)]) {
        assert_eq!(p.ParameterType, D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS);
        assert_eq!(p.ShaderVisibility, visibility);
        // SAFETY: `ParameterType` is `32BIT_CONSTANTS`.
        assert_eq!(unsafe { p.Anonymous.Constants.Num32BitValues }, dwords);
    }
}

#[test]
fn root_descriptor_flags_marks_only_read_only_layer_srvs_static_and_serializes() {
    use windows::Win32::Graphics::Direct3D12::*;

    // Provably read-only layer root SRVs (`SLOT_STRIDES`, `SLOT_SHIFTS`) get
    // DATA_STATIC_WHILE_SET_AT_EXECUTE.
    for slot in [
        larp_shader::emit::SLOT_STRIDES,
        larp_shader::emit::SLOT_SHIFTS,
    ] {
        assert_eq!(
            super::root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, slot),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
        );
    }
    // Title root CBVs stay DATA_VOLATILE (256B-aligned CBVs can bind GPU-owned
    // mutable `shadow.buffer` memory across cached `Sent` bindings).
    for slot in [0u8, 1, 7, 15] {
        assert_eq!(
            super::root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_CBV, slot),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
        );
    }
    // `SLOT_MEMORY` (concurrently mutated shared CPU directory), title root SRVs,
    // and RTAS root SRVs stay DATA_VOLATILE.
    for slot in [
        0u8,
        3,
        larp_shader::emit::SLOT_MEMORY,
        larp_shader::emit::sites::SLOT_RTAS,
        larp_shader::emit::sites::SLOT_RTAS + 1,
    ] {
        assert_eq!(
            super::root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_SRV, slot),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
        );
    }
    // All UAVs stay DATA_VOLATILE (never static), even if a UAV ever shared a
    // numeric slot with `SLOT_STRIDES` or `SLOT_SHIFTS`.
    for slot in [
        0u8,
        larp_shader::emit::SLOT_STRIDES,
        larp_shader::emit::SLOT_SHIFTS,
        larp_shader::emit::SLOT_FAULTS,
        larp_shader::emit::sites::SLOT_RT_COUNTS,
        crate::rt::SLOT_POOL,
    ] {
        assert_eq!(
            super::root_descriptor_flags(D3D12_ROOT_PARAMETER_TYPE_UAV, slot),
            D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE
        );
    }

    // Verify D3D12SerializeVersionedRootSignature accepts a combined root signature
    // containing static layer SRVs, volatile CBV, volatile title/memory SRV, and volatile UAV.
    let params = [
        (D3D12_ROOT_PARAMETER_TYPE_CBV, 0u8),
        (D3D12_ROOT_PARAMETER_TYPE_SRV, larp_shader::emit::SLOT_STRIDES),
        (D3D12_ROOT_PARAMETER_TYPE_SRV, larp_shader::emit::SLOT_SHIFTS),
        (D3D12_ROOT_PARAMETER_TYPE_SRV, larp_shader::emit::SLOT_MEMORY),
        (D3D12_ROOT_PARAMETER_TYPE_SRV, 1u8),
        (D3D12_ROOT_PARAMETER_TYPE_UAV, larp_shader::emit::SLOT_FAULTS),
    ]
    .map(|(kind, slot)| D3D12_ROOT_PARAMETER1 {
        ParameterType: kind,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: u32::from(slot),
                RegisterSpace: 1,
                Flags: super::root_descriptor_flags(kind, slot),
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    });
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
                ..Default::default()
            },
        },
    };
    let mut blob = None;
    let mut err = None;
    // SAFETY: valid versioned root signature description on stack.
    let res = unsafe { D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut err)) };
    assert!(res.is_ok(), "root signature serialization failed: {res:?}");
    assert!(blob.is_some());
}

/// A translation of `stage` in the dense layout whose user data take places 0 to
/// `n - 1`, in an order a program might first read them: a root constant, the
/// base of the table at root parameter 1, then (`n` past 2) list words of that
/// table (`USER_TABLE_WORD`) and a host word last.
fn dense(stage: larp_shader::HwStage, n: u32) -> larp_shader::emit::HostShader {
    use larp_shader::RootType;
    use larp_shader::emit::{USER_GROUP_BASE, USER_TABLE_WORD, USER_ZERO, UserData};
    let host_word = if stage == larp_shader::HwStage::Cs { USER_GROUP_BASE } else { USER_ZERO };
    let user_data = (0..n)
        .map(|index| {
            let (root, slot, dword) = match index {
                0 => (RootType::Constants, 0, 6),
                1 => (RootType::Table, 1, 0),
                i if i + 1 == n => (RootType::Other(host_word), 0, 0),
                i => (RootType::Other(USER_TABLE_WORD), 1, i - 2),
            };
            UserData { index, slot, root, dword }
        })
        .collect();
    larp_shader::emit::HostShader {
        stage,
        dxil: Vec::new(),
        user_data,
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        root_indexed_views: Vec::new(),
        half_views: Vec::new(),
        half_accesses: 0,
        lds_meetings: [0; 2],
        constant_reads: Vec::new(),
        slot_views: Vec::new(),
        promoted_srvs: Vec::new(),
    }
}

/// The stages a pipeline is made of, with their root parameters' visibility: a
/// graphics pipeline has two at most, vertex or mesh and pixel.
const STAGES: [(larp_shader::HwStage, windows::Win32::Graphics::Direct3D12::D3D12_SHADER_VISIBILITY); 4] = {
    use windows::Win32::Graphics::Direct3D12::*;
    [
        (larp_shader::HwStage::Vs, D3D12_SHADER_VISIBILITY_VERTEX),
        (larp_shader::HwStage::Ms, D3D12_SHADER_VISIBILITY_MESH),
        (larp_shader::HwStage::Ps, D3D12_SHADER_VISIBILITY_PIXEL),
        (larp_shader::HwStage::Cs, D3D12_SHADER_VISIBILITY_ALL),
    ]
};

#[test]
fn dense_user_data_at_the_cap_fit_their_root_constants_and_shared_layouts() {
    // Draws, mesh draws and dispatches set a stage's user data at their places
    // (`UserData::index`) in root constants of `user_data_dwords()` dwords, which also
    // size the buffer the shader declares. A program with list words stops at its
    // stage's cap (`user_words_cap`); there it still takes the root layout its stage
    // shares on Intel (`shared_layout`), whose words cover every place.
    for (stage, visibility) in STAGES {
        let cap = larp_shader::emit::user_words_cap(stage);
        let host = dense(stage, cap);
        assert_eq!(host.user_data_dwords(), cap, "{stage:?}");
        let mut params = Vec::new();
        let placed = super::hoist_user_data(&mut params, &[(host.user_data_dwords(), visibility)]);
        let (param, dwords) = placed[0].expect("user data");
        // SAFETY: `hoist_user_data` makes root constants.
        assert_eq!(unsafe { params[param as usize].Anonymous.Constants.Num32BitValues }, dwords);
        assert!(host.user_data.iter().all(|u| u.index < dwords), "{stage:?}");
        let layout = super::shared_layout(false, visibility, &host)
            .unwrap_or_else(|| panic!("{stage:?} at its cap ({cap}) passes its shared layout"));
        assert!(host.user_data.iter().all(|u| u.index < layout.words), "{stage:?}");
    }
}

#[test]
fn the_largest_root_signatures_stay_within_their_budget() {
    use windows::Win32::Graphics::Direct3D12::*;

    // The most a stage's root parameters take: its user data at its cap, or the
    // words its shared layout keeps if more, and every view that layout declares
    // (the most of the layer's own a stage reads), each a one-view table or a
    // root descriptor as a pipeline makes it (`tabled`). Budget, as the comment at
    // `shared_layout` gives it: 56 dwords for a graphics pair (40 constants, two
    // tables and seven descriptors), 49 for compute; D3D12 allows 64.
    let range = D3D12_DESCRIPTOR_RANGE1::default();
    let most = |stage, visibility| {
        let cap = larp_shader::emit::user_words_cap(stage);
        let layout = super::shared_layout(false, visibility, &dense(stage, cap)).expect("a shared layout");
        let mut params = vec![super::user_data_param(layout.words.max(cap), visibility)];
        for (slots, kind) in [(layout.srvs, D3D12_ROOT_PARAMETER_TYPE_SRV), (layout.uavs, D3D12_ROOT_PARAMETER_TYPE_UAV)] {
            for &slot in slots {
                params.push(if super::tabled(kind, slot) {
                    D3D12_ROOT_PARAMETER1 {
                        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                                NumDescriptorRanges: 1,
                                pDescriptorRanges: &range,
                            },
                        },
                        ShaderVisibility: visibility,
                    }
                } else {
                    D3D12_ROOT_PARAMETER1 {
                        ParameterType: kind,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                ShaderRegister: u32::from(slot),
                                RegisterSpace: larp_shader::emit::ROOT_CBV_SPACE,
                                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_NONE,
                            },
                        },
                        ShaderVisibility: visibility,
                    }
                });
            }
        }
        params
    };
    let [vs, ms, ps, cs] = STAGES.map(|(stage, visibility)| most(stage, visibility));
    let mut largest = 0;
    for first in [&vs, &ms] {
        let pair: Vec<_> = first.iter().chain(&ps).copied().collect();
        let (total, _) = super::root_cost(&pair);
        assert!(total <= 56, "a graphics pair takes {total} root dwords, past its budget of 56");
        largest = largest.max(total);
    }
    let (compute, _) = super::root_cost(&cs);
    assert!(compute <= 49, "compute takes {compute} root dwords, past its budget of 49");
    assert!(largest.max(compute) <= D3D12_MAX_ROOT_COST);
    // The vertex and pixel pair is the largest: 20 + 20 constants, two tables, seven
    // descriptors.
    assert_eq!((largest, compute), (56, 49));
}

fn translated(mut host: larp_shader::emit::HostShader) -> super::super::Translated {
    super::super::Translated {
        code: super::super::Code::take(&mut host),
        host,
        used: Vec::new(),
        stores: false,
        stores_by_address: false,
        stores_images: false,
        depth_first: false,
        diag: None,
        threads: None,
        replaced: false,
        binding_plan: Default::default(),
    }
}

/// A container with one signature `part` that has one element `name`: all that tells whether a
/// translated stage hands on its triangles or solves its barycentrics from them.
fn with_element(part: &[u8; 4], name: &str) -> Vec<u8> {
    let mut signature = Vec::new();
    for word in [1u32, 8, 0, 40, 0, 0, 3, 0, 0x0F0F, 0] {
        signature.extend(word.to_le_bytes());
    }
    signature.extend(name.as_bytes());
    signature.resize(signature.len().next_multiple_of(4) + 4, 0);
    let mut out = b"DXBC".to_vec();
    out.extend([0u8; 16]);
    for word in [1u32, 36 + 8 + signature.len() as u32, 1, 36] {
        out.extend(word.to_le_bytes());
    }
    out.extend(part);
    out.extend((signature.len() as u32).to_le_bytes());
    out.extend(signature);
    out
}

#[test]
fn a_mesh_pair_takes_its_triangle_codes_only_when_both_fit_the_own_translations() {
    use larp_shader::HwStage::{Ms, Ps};
    use larp_shader::emit::HostShader;

    let stage = |kind, replaced| {
        let mut t = translated(dense(kind, 4));
        t.replaced = replaced;
        super::Stage {
            plan: t.binding_plan(),
            shader: super::super::Shader::for_test("mesh pair", "triangles", t, None),
            user_data: None,
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            promoted_srvs: Vec::new(),
            walks_listed: false,
            heap_structures: false,
            quad: false,
            fallback: false,
        }
    };
    let made = |kind| {
        let mut host = dense(kind, 4);
        host.dxil = with_element(if kind == Ms { b"OSG1" } else { b"ISG1" }, "LARPCLIP");
        host
    };
    // The codes the pair gets where the translation of stage `at` is changed by `change`.
    let codes = |at: larp_shader::HwStage, change: &dyn Fn(&mut HostShader)| {
        super::triangles_handed_on_by(&[stage(Ms, false), stage(Ps, false)], |s| {
            let kind = s.translated().host.stage;
            let mut host = made(kind);
            if kind == at {
                change(&mut host);
            }
            Ok(host)
        })
    };
    let taken = codes(Ms, &|_| {}).expect("both stages fit");
    assert_eq!(taken.iter().map(|c| c.to_vec()).collect::<Vec<_>>(), [made(Ms).dxil, made(Ps).dxil]);

    for at in [Ms, Ps] {
        // As many dwords, read in another order.
        assert!(codes(at, &|h| h.user_data[2].dword += 1).is_none(), "{at:?}: another dword at a place");
        assert!(codes(at, &|h| h.user_data.swap(0, 1)).is_none(), "{at:?}: another order");
        assert!(codes(at, &|h| h.root_srvs.push(3)).is_none(), "{at:?}: a view the signature lacks");
        assert!(codes(at, &|h| h.half_views.push((1, 9))).is_none(), "{at:?}: a view of another kind");
        assert!(codes(at, &|h| h.slot_views.push((1, 9))).is_none(), "{at:?}: a slot not kept");
        let view = larp_shader::emit::PromotedSrv {
            register: larp_shader::emit::PROMOTED_SRV_BASE,
            slot: 1,
            entry: 9,
            reach: 16,
            sized: false,
        };
        assert!(codes(at, &|h| h.promoted_srvs.push(view)).is_none(), "{at:?}: a root view the signature lacks");
        // The translator had no room for the triangles, or the stage does not read them.
        assert!(codes(at, &|h| h.dxil = Vec::new()).is_none(), "{at:?}: no triangles");
    }
    let refused = super::triangles_handed_on_by(&[stage(Ms, false), stage(Ps, false)], |_| Err("refused".to_owned()));
    assert!(refused.is_none());
    // A replacement's code is not the translator's.
    let replaced = super::triangles_handed_on_by(&[stage(Ms, false), stage(Ps, true)], |s| Ok(made(s.translated().host.stage)));
    assert!(replaced.is_none());
}

// These are the five-word records that the shader cache hands to Plan::of.
// A root constant masked to ten bits selects a 32-byte descriptor.
fn heap_plan(records: &[u32], strides: bool, replaced: bool) -> super::Plan {
    super::Plan::of(&heap_translation(records, strides, replaced))
}

fn heap_translation(records: &[u32], strides: bool, replaced: bool) -> super::super::Translated {
    let mut host = dense(larp_shader::HwStage::Cs, 2);
    if strides {
        host.root_srvs.push(larp_shader::emit::SLOT_STRIDES);
    }
    host.root_indexed_views = records.iter().map(|&constant_dword| larp_shader::resource::RootIndexedView {
        table_slot: 0,
        constant_slot: 0,
        constant_dword,
        byte_offset: 0,
        shift: 5,
    }).collect();
    let mut t = translated(host);
    t.replaced = replaced;
    t
}

const ROOT_BUFFER: u32 = (3 << 30) | (10 << 8) | 6;
const DYNAMIC_BUFFER: u32 = 1 << 30;
const HEAP_TEXTURE: u32 = 2 << 30;

#[test]
fn stride_pruned_heap_buffers_keep_copy_dependencies() {
    for (record, known) in [(HEAP_TEXTURE, true), (DYNAMIC_BUFFER, false), (ROOT_BUFFER, false)] {
        let t = heap_translation(&[record], false, false);
        let plan = t.binding_plan();
        assert!(!plan.needs_strides);
        let stage = super::Stage {
            shader: super::super::Shader::for_test("compute", "heap-hazards", t, None),
            user_data: None,
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            promoted_srvs: vec![],
            root_uavs: Vec::new(),
            walks_listed: false,
            heap_structures: false,
            quad: false,
            fallback: false,
            plan,
        };
        assert_eq!(crate::host::stage_buffers_known(&stage), known, "{record:#x}");
    }
}

#[test]
fn a_heap_buffer_survives_stride_pruning_and_keeps_its_exact_pick() {
    let plan = heap_plan(&[ROOT_BUFFER], false, false);
    assert!(plan.uses_heap_buffers && !plan.needs_strides);
    assert_eq!(plan.heap_buffer, Some(larp_shader::resource::HeapUse::RootIndexedHeap {
        slot: 0, dword: 6, right: 0, mask: 1023, left: 5, offset: 0,
    }));
}

#[test]
fn mixed_and_unresolved_heap_buffers_require_the_sweep() {
    for records in [&[DYNAMIC_BUFFER][..], &[ROOT_BUFFER, DYNAMIC_BUFFER], &[ROOT_BUFFER, ROOT_BUFFER + 1]] {
        let plan = heap_plan(records, false, false);
        assert!(plan.uses_heap_buffers && !plan.needs_strides, "{records:?}");
        assert_eq!(plan.heap_buffer, None, "{records:?}");
    }
}

#[test]
fn heap_textures_alone_do_not_prepare_buffers() {
    let plan = heap_plan(&[HEAP_TEXTURE], false, false);
    assert!(!plan.uses_heap_buffers && !plan.needs_strides);
    assert_eq!(plan.heap_buffer, None);
}

#[test]
fn explicit_replacement_strides_require_the_sweep_even_without_heap_metadata() {
    for records in [&[][..], &[ROOT_BUFFER]] {
        let plan = heap_plan(records, true, true);
        assert!(plan.uses_heap_buffers && plan.needs_strides);
        assert_eq!(plan.heap_buffer, None);
    }
}

#[test]
fn a_program_with_list_words_has_the_lists_built_that_they_come_from() {
    use larp_shader::emit::SLOT_TABLES;

    // A bind fills list words (`USER_TABLE_WORD`) from the lists it builds for the
    // program's tables (`State::bind`): a program that reads its list words alone,
    // without `t<SLOT_TABLES>`, still has them built.
    for (stage, _) in STAGES {
        let words = super::Plan::of(&translated(dense(stage, 8)));
        assert!(words.user_data.has_words() && words.lists, "{stage:?}");
        let mut listed = dense(stage, 2);
        listed.root_srvs.push(SLOT_TABLES);
        let listed = super::Plan::of(&translated(listed));
        assert!(!listed.user_data.has_words() && listed.lists, "{stage:?}");
        let neither = super::Plan::of(&translated(dense(stage, 2)));
        assert!(!neither.user_data.has_words() && !neither.lists, "{stage:?}");
    }
}

/// Only the programs that read the scene's records of 68 and of 116 bytes get a view of their
/// own for each list of 64-byte records.
#[test]
fn programs_that_look_up_ray_hits_get_an_end_on_their_64_byte_records() {
    use larp_shader::ResourceType::{Srv, Uav};
    let list = |kind, slot, entry: u32, stride| larp_shader::UsedResource {
        kind,
        root: larp_shader::RootType::Table,
        table_offset_dwords: entry * 8,
        lower_bound: entry,
        stride,
        dwords: 8,
        user_data: 0,
        slot,
    };
    let bits = |used: &[larp_shader::UsedResource], slot_views: &[(u8, u32)]| {
        let mut host = dense(larp_shader::HwStage::Cs, 8);
        host.slot_views = slot_views.to_vec();
        let plan = super::Plan::of(&super::super::Translated {
            code: super::super::Code::take(&mut host),
            host,
            used: used.to_vec(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            depth_first: false,
            diag: None,
            threads: None,
            replaced: false,
            binding_plan: Default::default(),
        });
        let mut entries: Vec<(u8, usize)> = Vec::new();
        for table in &plan.tables {
            assert!(!table.every_slot);
            for (at, word) in table.slot_bits.iter().enumerate() {
                entries.extend((0..64).filter(|k| word & 1 << k != 0).map(|k| (table.slot, at * 64 + k)));
            }
        }
        entries
    };
    let lookup = [
        list(Srv, 2, 7, 64),
        list(Srv, 2, 13, 4),
        list(Srv, 2, 28, 116),
        list(Srv, 2, 29, 68),
        list(Srv, 2, 70, 64),
        list(Uav, 2, 31, 64),
        list(Srv, 3, 5, 64),
    ];
    assert_eq!(bits(&lookup, &[]), [(2, 7), (2, 70), (3, 5)]);
    // The entries the program itself takes as slots stay beside them.
    assert_eq!(bits(&lookup, &[(2, 13), (2, 7)]), [(2, 7), (2, 13), (2, 70), (3, 5)]);
    // Without one of the two lists the program looks no hit up, though it reads the same paint.
    for left_out in [2, 3] {
        let mut draw = lookup.to_vec();
        draw.remove(left_out);
        assert_eq!(bits(&draw, &[]), []);
        assert_eq!(bits(&draw, &[(2, 13)]), [(2, 13)]);
    }
    // A written list of the right size is not one of the scene's.
    let mut written = lookup;
    written[2].kind = Uav;
    assert_eq!(bits(&written, &[]), []);
}

#[test]
fn live_pipeline_variants_share_their_translation_plan_without_pinning_it() {
    use std::sync::{Arc, Barrier};

    fn translated(n: u32, half_dwords: &[u32]) -> super::super::Translated {
        let mut host = dense(larp_shader::HwStage::Cs, n);
        host.half_views = half_dwords.iter().map(|&dword| (1, dword)).collect();
        host.slot_views = vec![(1, 65)];
        super::super::Translated {
            code: super::super::Code::take(&mut host),
            host,
            used: Vec::new(),
            stores: false,
            stores_by_address: false,
            stores_images: false,
            depth_first: false,
            diag: None,
            threads: None,
            replaced: false,
            binding_plan: Default::default(),
        }
    }

    let shader = super::super::Shader::for_test(
        "compute",
        "binding-plan-sharing",
        translated(8, &[17, 8, 17]),
        Some(translated(2, &[33])),
    );
    let prepare = |fallback| {
        let translated = if fallback {
            shader.translate_unreplaced(false).expect("fixture fallback")
        } else {
            shader.translated().expect("fixture normal translation")
        };
        super::Stage {
            shader: Arc::clone(&shader),
            user_data: None,
            root_cbvs: Vec::new(),
            root_srvs: Vec::new(),
            root_uavs: Vec::new(),
            promoted_srvs: Vec::new(),
            walks_listed: false,
            heap_structures: false,
            quad: false,
            fallback,
            plan: translated.binding_plan(),
        }
    };

    // Retain every stage until all workers finish. Even if the cold work is
    // serialized by the OS, all of their published plans must overlap.
    const WORKERS: usize = 8;
    let start = Barrier::new(WORKERS);
    let mut stages = std::thread::scope(|scope| {
        let prepare = &prepare;
        let start = &start;
        (0..WORKERS)
            .map(|_| scope.spawn(move || {
                start.wait();
                prepare(false)
            }))
            .collect::<Vec<_>>()
            .into_iter()
            .map(|join| join.join().expect("concurrent plan"))
            .collect::<Vec<_>>()
    });
    let last = stages.pop().expect("a live stage");
    assert!(stages.iter().all(|stage| Arc::ptr_eq(&stage.plan, &last.plan)));

    let fallback = prepare(true);
    assert!(!Arc::ptr_eq(&last.plan, &fallback.plan));
    assert!(!fallback.plan.user_data.has_words() && !fallback.plan.lists);
    assert_eq!(fallback.plan.tables[0].halves, [4]);

    let check_normal = |plan: &super::Plan| {
        assert!(plan.user_data.has_words() && plan.lists);
        assert_eq!(plan.tables.len(), 1);
        let table = &plan.tables[0];
        assert_eq!(table.slot, 1);
        assert_eq!(table.half_dwords, [17, 8, 17]);
        assert_eq!(table.halves, [1, 2]);
        assert_eq!(table.slot_bits, [0, 2]);
    };
    check_normal(&last.plan);
    let old = Arc::downgrade(&last.plan);
    drop(stages);
    assert_eq!(old.strong_count(), 1);
    drop(last);
    assert!(old.upgrade().is_none(), "shader and fallback do not pin the normal plan");
    assert_eq!(fallback.plan.tables[0].halves, [4]);

    let rebuilt = prepare(false);
    check_normal(&rebuilt.plan);
    assert!(!old.ptr_eq(&Arc::downgrade(&rebuilt.plan)));
}
