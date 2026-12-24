//! Optional compute-dispatch buffer copies on direct command lists.
use crate::{
    barriers,
    host::{self, Host, HostList},
    shadow::Shadow,
};
use std::sync::OnceLock;
use windows::Win32::Graphics::Direct3D12::*;

pub(crate) const COPY: &str = r"
cbuffer Size : register(b0) { uint words; };
ByteAddressBuffer src : register(t0);
RWByteAddressBuffer dst : register(u0);
[numthreads(64,1,1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (id.x < words) dst.Store(id.x * 4, src.Load(id.x * 4));
}
";

/// Process-wide compute pipeline used by `LARP_COMPUTE_COPY_DIRECT` to copy
/// disjoint, 16-byte aligned default-heap buffers on a direct list.
pub(crate) struct ComputeCopyEngine {
    root: ID3D12RootSignature,
    pso: ID3D12PipelineState,
}

fn dispatch_words(src: u64, dst: u64, bytes: u64, writable: bool) -> Option<u32> {
    // Root raw views start on 16 bytes. The last group masks unused lanes.
    (writable
        && src != 0
        && dst != 0
        && (src | dst) & 15 == 0
        && (4..=256 * 1024).contains(&bytes)
        && bytes.is_multiple_of(4))
    .then_some((bytes / 4) as u32)
}

impl ComputeCopyEngine {
    fn new(device: &ID3D12Device) -> windows::core::Result<Self> {
        let root = host::root_signature_from_params(
            device,
            &[
                host::root_param_constants(0, 1),
                host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 0),
                host::root_param_descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
            ],
        )?;
        let pso = crate::indirect::compile_pipeline(device, &root, COPY)?;
        Ok(Self { root, pso })
    }

    /// Record a direct-list compute copy when both buffers are disjoint,
    /// non-aliased default-heap allocations with 16-byte aligned raw views,
    /// whole 32-bit words up to 256 KiB, and a UAV-writable destination.
    /// Returns `false` when the copy must fall back to `CopyBufferRegion`.
    pub(crate) fn record(
        list: &HostList,
        host: &Host,
        (src, from): (&Shadow, u64),
        (dst, to): (&Shadow, u64),
        bytes: u64,
    ) -> bool {
        let Some((a, b)) = crate::list::buffer_side(src, from, bytes)
            .zip(crate::list::buffer_side(dst, to, bytes))
        else {
            return false;
        };
        if a.meets(&b) || src.uploaded() || dst.uploaded() {
            return false;
        }
        let (s, d) = (src.gpu(from), dst.gpu(to));
        let Some(words) = dispatch_words(
            s,
            d,
            bytes,
            dst.host_shape()
                .1
                .contains(D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS),
        ) else {
            return false;
        };
        if !barriers::compute_allowed(src, dst) {
            return false;
        }
        static ENGINE: OnceLock<Option<ComputeCopyEngine>> = OnceLock::new();
        let Some(engine) = ENGINE.get_or_init(|| {
            Self::new(&host.device)
                .inspect_err(|e| {
                    tracing::warn!(
                        error = %e,
                        "compute copy: using buffer copies after pipeline failure (said once)"
                    )
                })
                .ok()
        }) else {
            return false;
        };
        barriers::compute_edge(list, &src.buffer, &dst.buffer, false);
        list.leave_mesh();
        // SAFETY: copy_owned checked the spans, compute_edge retained both buffers,
        // and the process owns the pipeline. No lane accesses beyond words.
        unsafe {
            list.list.SetComputeRootSignature(&engine.root);
            list.list.SetPipelineState(&engine.pso);
            list.list.SetComputeRoot32BitConstant(0, words, 0);
            list.list.SetComputeRootShaderResourceView(1, s);
            list.list.SetComputeRootUnorderedAccessView(2, d);
            list.list.Dispatch(words.div_ceil(64), 1, 1);
        }
        list.internal_pass_bound();
        barriers::compute_edge(list, &src.buffer, &dst.buffer, true);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_tail_and_reject_bad_views() {
        assert_eq!(dispatch_words(16, 512, 260, true), Some(65));
        assert_eq!(dispatch_words(16, 512, 4, true), Some(1));
        assert_eq!(dispatch_words(16, 512, 256 * 1024, true), Some(65_536));
        for (src, dst, len, uav) in [
            (0, 512, 4, true),
            (16, 0, 4, true),
            (20, 512, 4, true),
            (16, 516, 4, true),
            (16, 512, 3, true),
            (16, 512, 0, true),
            (16, 512, 262_148, true),
            (16, 512, 4, false),
        ] {
            assert_eq!(dispatch_words(src, dst, len, uav), None);
        }
    }

    #[test]
    fn reject_shared_storage_and_overlapping_addresses() {
        let side = |id, guest, gpu| barriers::CopySide::buffer(id, guest, gpu, 32).unwrap();
        let a = side(1, 32, 128);
        assert!(a.meets(&side(1, 64, 160)));
        assert!(a.meets(&side(2, 48, 160)));
        assert!(a.meets(&side(2, 64, 144)));
        assert!(!a.meets(&side(2, 64, 160)));
    }

    #[test]
    fn direct_stream_ops_copy_shader_compiles() {
        use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
        use windows::Win32::Graphics::Direct3D::ID3DBlob;
        use windows::core::{PCSTR, s};

        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        // SAFETY: the source and entry/target literals live for the call.
        let res = unsafe {
            D3DCompile(
                COPY.as_ptr().cast(),
                COPY.len(),
                PCSTR::null(),
                None,
                None,
                s!("main"),
                s!("cs_5_1"),
                0,
                0,
                &mut code,
                Some(&mut errors),
            )
        };
        assert!(res.is_ok(), "direct_stream_ops COPY shader failed to compile: {res:?}");
        let blob = code.expect("compiled DXBC blob");
        // SAFETY: valid COM blob returned by D3DCompile.
        assert!(unsafe { blob.GetBufferSize() } > 0);
    }
}
