//! Opt-in scope selection for internal barriers (`LARP_BARRIER_COMPILER`).
//!
//! Runtime-only (`Cache: NONE`) switch that narrows four barrier paths without
//! changing shader translation or PSO descriptions:
//! - native deferred RT structure copies (`scope_structure`),
//! - proven root-UAV writes after `Wait::WindowVisibility`,
//! - texture shader-read barriers that cannot be copied without a bracket (`copy_reads`),
//! - mapped indirect clamp budgets outside diagnostics builds (`use_mapped_budget`).

/// Whether `LARP_BARRIER_COMPILER` is enabled for this process (default off).
/// Promote individual paths to default or remove the switch once Windows NVIDIA,
/// Windows AMD, and Linux/Proton validation completes.
pub(crate) fn enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| larp_core::switch::on("LARP_BARRIER_COMPILER"))
}

/// Whether a deferred RT structure copy should flush any pending build batch
/// and emit targeted per-resource UAV barriers instead of an enhanced global
/// RTAS barrier. Kept off under Wine, where vkd3d-proton requires explicit
/// `COPY_RTAS` stage ordering.
pub(crate) fn scope_structure(compiler: bool, deferred: bool, wine: bool) -> bool {
    compiler && deferred && !wine
}

/// Whether a texture entering a shader-read layout must also widen its barrier
/// access/sync with `COPY_SOURCE` / `COPY` for unbracketed host copies
/// (non-title-filled textures tracked in `TARGETS_AT`, castable textures, or
/// active frame-generation / hudless capture).
pub(crate) fn copy_reads(title_filled: bool, casts: &[u32], capture: bool) -> bool {
    !title_filled || !casts.is_empty() || capture
}

/// Whether `HostList::make_card_budget` should skip allocating a separate
/// device-local card-budget buffer and reuse the list's mapped UAV budget
/// directly (eliminating per-list zero/readback transfers and barriers).
/// Kept off in `diagnostics` builds so card-budget counters and diagnostics
/// barriers remain exercisable.
pub(crate) fn use_mapped_budget(compiler: bool, diagnostics: bool) -> bool {
    compiler && !diagnostics
}

/// Only valid between two guest recordings on the same open direct list.
/// The caller guarantees a fresh guest binding cache and complete replay of
/// all other fixed state. Foreign state, unsupported VRS or RT require ClearState.
#[derive(Debug, PartialEq)]
pub(crate) struct SoftBoundarySplicer {
    stencil: u32,
    blend: [f32; 4],
    topology: windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY,
    rate: windows::Win32::Graphics::Direct3D12::D3D12_SHADING_RATE,
}

impl SoftBoundarySplicer {
    pub(crate) fn vrs_supported() -> bool {
        #[cfg(test)]
        if crate::host::host().is_none() {
            return true;
        }
        crate::host::host().is_some_and(|h| h.variable_shading_rate())
    }

    fn plan(enabled: bool, replayable: bool, rt: bool) -> Option<Self> {
        (enabled && replayable && !rt && Self::vrs_supported()).then_some(Self {
            stencil: 0,
            blend: [1.0; 4],
            topology: windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_UNDEFINED,
            rate: windows::Win32::Graphics::Direct3D12::D3D12_SHADING_RATE_1X1,
        })
    }

    /// Whether the given boundary flags will take the soft dynamic reset path
    /// rather than falling back to `ClearState(None)`.
    pub(crate) fn will_soft(enabled: bool, replayable: bool, rt: bool) -> bool {
        Self::plan(enabled, replayable, rt).is_some()
    }

    /// Resets dynamic state between merged guests on an open direct list,
    /// falling back to `ClearState(None)` when RT or foreign state was touched.
    /// Returns `true` on the soft path and `false` on `ClearState` fallback.
    pub(crate) fn reset_with(
        list: &crate::host::HostList,
        enabled: bool,
        replayable: bool,
        rt: bool,
    ) -> bool {
        let plan = Self::plan(
            enabled,
            replayable && list.is_direct && !list.compute_list,
            rt,
        );
        // SAFETY: the boundary owner supplies an open recording. Only direct
        // lists with per-draw shading rate support take the dynamic path.
        unsafe {
            if let Some(state) = plan {
                list.list.OMSetStencilRef(state.stencil);
                list.list.OMSetBlendFactor(Some(&state.blend));
                list.list.IASetPrimitiveTopology(state.topology);
                list.list7.RSSetShadingRate(state.rate, None);
                crate::draw::depth_bounds(list, 0.0, 1.0);
                true
            } else {
                list.list.ClearState(None);
                false
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deferred_structure_copies_keep_wine_ordering() {
        assert!(scope_structure(true, true, false));
        assert!(!scope_structure(false, true, false));
        assert!(!scope_structure(true, false, false));
        assert!(!scope_structure(true, true, true));
    }

    #[test]
    fn placed_alias_after_failed_native_cast_still_requires_copy_scope() {
        assert!(!copy_reads(true, &[], false));
        assert!(copy_reads(true, &[28], false));
        assert!(copy_reads(false, &[], false));
        assert!(copy_reads(true, &[], true));
    }

    #[test]
    fn mapped_budget_applies_only_when_compiler_enabled_outside_diagnostics() {
        assert!(use_mapped_budget(true, false));
        assert!(!use_mapped_budget(false, false));
        assert!(!use_mapped_budget(true, true));
        assert!(!use_mapped_budget(false, true));
    }
}
