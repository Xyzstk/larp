//! A hardware and capability report for support: the host adapter, the
//! D3D12 feature tiers it reports, the Agility SDK runtime in use and the
//! upscaler/frame-generation libraries beside `larp.exe`.
//!
//! `larp gpu-report` prints [`Capabilities`] as Markdown, or as one JSON
//! object with `--json`. Everything here is read-only: a bare D3D12 device
//! (no swap chain, no window, no queues), registry reads, and the
//! `VS_FIXEDFILEINFO` of library files. NGX and FidelityFX are never
//! initialised; only their files are named.
//!
//! The output is deterministic: no timestamps, and every list has a fixed
//! order, so two reports from the same machine can be compared directly.
//! Absolute paths are not part of the data; [`redact`] is applied to every
//! free-form string as well (profile roots become `<profile>`, the machine
//! name and domain become `<host>`/`<domain>`).
//!
//! This is a diagnostic report, not an acceptance gate: missing capabilities
//! are WARN or INFO lines; a probe stage that fails is a FAIL line, and the
//! report is then marked partial and exits non-zero.
//! The runtime DXR fail-fast policy is enforced by the launch path, not here.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::LUID;
use windows::Win32::Graphics::Direct3D::{
    D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_12_0, D3D_FEATURE_LEVEL_12_1,
    D3D_FEATURE_LEVEL_12_2,
};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use crate::dlss::wide;

/// The version of the report's layout: bump when a field is removed or its
/// meaning changes. Fields may be added without a bump.
pub const SCHEMA: u64 = 1;

/// The SDK version of the Agility runtime Windows is asked for, and where
/// that decision came from. Built by `apps/larp/src/agility.rs` (which owns
/// the data exports) and read back for the report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgilityRuntime {
    /// `D3D12SDKVersion`: what `d3d12.dll` reads when it loads.
    pub requested_sdk_version: u32,
    /// The SDK version of the system's own `D3D12Core.dll`.
    pub system_sdk_version: u32,
    /// Why that runtime was chosen, without absolute paths.
    pub source: String,
}

/// Windows and the process, as reported.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OsInfo {
    /// E.g. `Windows 11 Pro`.
    pub name: String,
    /// E.g. `25H2`, if the system names one.
    pub display_version: Option<String>,
    /// Major build number, e.g. `26200`.
    pub build: Option<String>,
    /// Update build revision (`UBR`), e.g. `9711`.
    pub ubr: Option<u32>,
    /// The process' architecture (`x86_64`).
    pub arch: &'static str,
}

/// The physical adapter the D3D12 device was made on.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AdapterInfo {
    pub description: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub subsystem_id: u32,
    pub revision: u32,
    pub luid_high: u32,
    pub luid_low: u32,
    pub dedicated_video_memory: u64,
    pub dedicated_system_memory: u64,
    pub shared_system_memory: u64,
    /// The driver package (UMD) version, four dotted components.
    pub driver_version: Option<String>,
    /// The adapter's `DriverDateData`, as `YYYY-MM-DD`.
    pub driver_date: Option<String>,
    /// NVAPI's CPU-visible video memory (the BAR1 aperture), read only.
    pub bar1_bytes: Option<u64>,
}

/// The D3D12 feature tiers the probe reads, each because a triage decision
/// or a layer code path depends on it:
///
/// - `feature_level` and `shader_model`: the host device level and the
///   shader model translated shaders target.
/// - `tiled_resources_tier`: the sparse/reserved resources path
///   (`crate::sparse`, the ray-tracing pool).
/// - `raytracing_tier`: the DXR 1.1 diagnostic; runtime policy is enforced at launch.
/// - `mesh_shader_tier`: whether the host can make mesh pipelines
///   (`crate::host`).
/// - `enhanced_barriers`: required by the host device.
/// - `relaxed_format_casting` and `gpu_upload_heap`: host paths that fall
///   back when absent (`crate::host`).
/// - `wave_lane_min`/`wave_lane_max`: the wave width shader translation is
///   sized for (`crate::host`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Features {
    /// `11_0`, `11_1`, `12_0`, `12_1` or `12_2`.
    pub feature_level: String,
    /// `HighestShaderModel`: 96 is 6.0, 107 would be 6.11.
    pub shader_model: Option<u32>,
    /// `None` below: the query that reads it failed, so the value is unknown
    /// (reported as unavailable), never D3D12's zero default.
    pub tiled_resources_tier: Option<u32>,
    pub raytracing_tier: Option<u32>,
    pub mesh_shader_tier: Option<u32>,
    pub enhanced_barriers: Option<bool>,
    pub relaxed_format_casting: Option<bool>,
    pub gpu_upload_heap: Option<bool>,
    pub wave_lane_min: Option<u32>,
    pub wave_lane_max: Option<u32>,
}

/// Whether an optional library file could be inspected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LibraryStatus {
    /// The file was found and read; `version` says whether it has a version
    /// resource.
    Found,
    /// The file is present but could not be read (locked, denied, or not a
    /// file), so its version is unknown.
    Unreadable,
    /// No such file in any folder searched.
    Missing,
}

/// One file an upscaler or frame generator loads. `location` is a folder
/// relative to the executable (`""` for the executable's own folder), never
/// an absolute path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryInfo {
    /// What the file is for.
    pub library: &'static str,
    /// The file name only.
    pub file: &'static str,
    /// Whether the file was found/read, present but unreadable, or missing.
    pub status: LibraryStatus,
    /// The folder it was found in, relative to the executable; `None` where
    /// it was not found.
    pub location: Option<String>,
    /// The file's `VS_FIXEDFILEINFO` version.
    pub version: Option<[u16; 4]>,
}

/// A WARN/FAIL-style line for triage.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// `fail`, `warn` or `info`.
    pub level: &'static str,
    pub text: String,
}

/// A stage of the probe that failed, and why. `stage` is a short label
/// (`device creation`, `adapter enumeration`, `feature query
/// D3D12_OPTIONS5`, ...); `reason` is redacted when rendered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportFailure {
    pub stage: String,
    pub reason: String,
}

/// Another hardware adapter DXGI enumerated. Shown even when no device can
/// be made, so a report from a machine with no usable D3D12 device still
/// names its hardware.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdapterSummary {
    pub description: String,
    pub vendor_id: u32,
    pub device_id: u32,
}

/// What a device probe could collect. The live probe builds this from
/// [`create_host_device`](crate::host::create_host_device); tests build it
/// directly, so every failure path renders without real hardware.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Probe {
    /// Every hardware adapter DXGI enumerated, selected or not.
    pub adapters: Vec<AdapterSummary>,
    /// The adapter the device was made on, if a device was made.
    pub adapter: Option<AdapterInfo>,
    pub features: Option<Features>,
    /// Stages that failed; empty for a complete report.
    pub failures: Vec<ReportFailure>,
}

/// Everything `larp gpu-report` prints.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub larp_version: &'static str,
    pub os: OsInfo,
    pub adapter: Option<AdapterInfo>,
    /// Every hardware adapter DXGI enumerated, selected or not.
    pub adapters: Vec<AdapterSummary>,
    pub features: Option<Features>,
    pub agility: Option<AgilityRuntime>,
    /// The version of `D3D12\D3D12Core.dll` beside the executable.
    pub agility_core_version: Option<[u16; 4]>,
    pub libraries: Vec<LibraryInfo>,
    pub diagnostics: Vec<Diagnostic>,
    /// The stages that failed. Non-empty means the report is partial.
    pub failures: Vec<ReportFailure>,
    /// True when a device or feature query failed; the report still renders.
    pub partial: bool,
}

impl Capabilities {
    /// Probes this machine. Failures are recorded in [`Capabilities::failures`]
    /// rather than returned: the report still says what the machine, its
    /// adapters and its files look like.
    pub fn collect(agility: Option<AgilityRuntime>) -> Self {
        let probe = probe();
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf));
        let agility_core_version = exe_dir
            .as_ref()
            .and_then(|dir| std::fs::read(dir.join("D3D12").join("D3D12Core.dll")).ok())
            .and_then(|bytes| crate::dlssfg::file_version(&bytes));
        let libraries = libraries_beside(exe_dir.as_deref());
        Self::assemble(probe, agility, os_info(), agility_core_version, libraries)
    }

    /// Builds a report from a probe and the parts that do not need a device.
    /// Tests use this with synthetic probes; `collect` uses it with the live
    /// probe, registry and file scan.
    fn assemble(
        probe: Probe,
        agility: Option<AgilityRuntime>,
        os: OsInfo,
        agility_core_version: Option<[u16; 4]>,
        libraries: Vec<LibraryInfo>,
    ) -> Self {
        let diagnostics = diagnostics(
            probe.adapter.as_ref(),
            probe.features.as_ref(),
            agility.as_ref(),
            &libraries,
        );
        let partial = !probe.failures.is_empty();
        Self {
            larp_version: env!("CARGO_PKG_VERSION"),
            os,
            adapter: probe.adapter,
            adapters: probe.adapters,
            features: probe.features,
            agility,
            agility_core_version,
            libraries,
            diagnostics,
            failures: probe.failures,
            partial,
        }
    }

    /// The report as Markdown, ending in a newline.
    pub fn to_markdown(&self) -> String {
        let mut out = String::new();
        out.push_str("# larp GPU report\n\n");
        out.push_str(&format!("- **larp**: {}\n", self.larp_version));
        out.push_str(&format!("- **OS**: {}\n", self.os_name()));
        if self.partial {
            out.push_str("- **Host device**: partial report (see Failures)\n");
        } else {
            out.push_str("- **Host device**: D3D12 device created\n");
        }
        out.push_str(
            "- **Scope**: diagnostic report only; missing capabilities are listed, not enforced. \
             The DXR fail-fast policy is the launch path's, not this command's.\n",
        );
        out.push_str("\n## Adapter\n\n");
        match &self.adapter {
            Some(adapter) => {
                out.push_str("| Field | Value |\n|---|---|\n");
                row(&mut out, "Description", &adapter.description);
                row(
                    &mut out,
                    "Vendor ID",
                    &format!("{:#06x}", adapter.vendor_id),
                );
                row(
                    &mut out,
                    "Device ID",
                    &format!("{:#06x}", adapter.device_id),
                );
                row(
                    &mut out,
                    "Subsystem ID",
                    &format!("{:#010x}", adapter.subsystem_id),
                );
                row(&mut out, "Revision", &format!("{}", adapter.revision));
                row(
                    &mut out,
                    "LUID",
                    &format!("{:08x}:{:08x}", adapter.luid_high, adapter.luid_low),
                );
                row(
                    &mut out,
                    "Dedicated VRAM",
                    &size_text(adapter.dedicated_video_memory),
                );
                row(
                    &mut out,
                    "Dedicated system memory",
                    &size_text(adapter.dedicated_system_memory),
                );
                row(
                    &mut out,
                    "Shared system memory",
                    &size_text(adapter.shared_system_memory),
                );
                row(
                    &mut out,
                    "Driver version",
                    adapter.driver_version.as_deref().unwrap_or("not available"),
                );
                row(
                    &mut out,
                    "Driver date",
                    adapter.driver_date.as_deref().unwrap_or("not available"),
                );
                match adapter.bar1_bytes {
                    Some(bytes) => row(
                        &mut out,
                        "BAR1 (CPU-visible VRAM, NVAPI)",
                        &size_text(bytes),
                    ),
                    None => row(&mut out, "BAR1 (CPU-visible VRAM, NVAPI)", "not reported"),
                }
            }
            None => out.push_str("(no adapter was selected; no D3D12 device was made)\n"),
        }
        if !self.adapters.is_empty() {
            out.push_str("\nHardware adapters DXGI enumerated (the first is the one the host would prefer):\n\n");
            for adapter in &self.adapters {
                out.push_str(&format!(
                    "- {} ({:#06x}:{:#06x})\n",
                    cell(&redact(&adapter.description)),
                    adapter.vendor_id,
                    adapter.device_id
                ));
            }
        } else if self.adapter.is_none() {
            out.push_str("(no hardware adapter was enumerated)\n");
        }
        out.push_str("\n## Failures\n\n");
        if self.failures.is_empty() {
            out.push_str("No probe stage failed.\n");
        } else {
            for failure in &self.failures {
                out.push_str(&format!(
                    "- **FAIL** (`{}`): {}\n",
                    cell(&failure.stage),
                    cell(&redact(&failure.reason))
                ));
            }
        }
        out.push_str("\n## D3D12 features");
        if self.partial && self.features.is_some() {
            out.push_str(" (partial)");
        }
        out.push_str("\n\n");
        match &self.features {
            Some(f) => {
                out.push_str("| Feature | Value |\n|---|---|\n");
                row(&mut out, "Feature level", &f.feature_level);
                row(&mut out, "Highest shader model", &f.shader_model_text());
                row(
                    &mut out,
                    "Tiled resources tier",
                    &known(f.tiled_resources_tier, plain_tier_text),
                );
                row(
                    &mut out,
                    "Raytracing tier (DXR)",
                    &known(f.raytracing_tier, tier_text),
                );
                row(
                    &mut out,
                    "Mesh shader tier",
                    &known(f.mesh_shader_tier, tier_text),
                );
                row(
                    &mut out,
                    "Enhanced barriers",
                    &known(f.enhanced_barriers, yes_no),
                );
                row(
                    &mut out,
                    "Relaxed format casting",
                    &known(f.relaxed_format_casting, yes_no),
                );
                row(
                    &mut out,
                    "GPU upload heap",
                    &known(f.gpu_upload_heap, yes_no),
                );
                row(
                    &mut out,
                    "Wave lanes (min..max)",
                    &match (f.wave_lane_min, f.wave_lane_max) {
                        (Some(min), Some(max)) => format!("{min}..{max}"),
                        _ => UNAVAILABLE.to_owned(),
                    },
                );
            }
            None => out.push_str("(no device was queried)\n"),
        }
        out.push_str("\n## Agility SDK\n\n");
        match &self.agility {
            Some(agility) => {
                out.push_str("| Field | Value |\n|---|---|\n");
                row(
                    &mut out,
                    "Requested SDK version",
                    &agility.requested_sdk_version.to_string(),
                );
                row(
                    &mut out,
                    "System runtime SDK version",
                    &agility.system_sdk_version.to_string(),
                );
                row(&mut out, "Runtime source", &agility.source);
                row(
                    &mut out,
                    "D3D12\\D3D12Core.dll beside larp.exe",
                    &self
                        .agility_core_version
                        .map(version_text)
                        .unwrap_or_else(|| "absent".to_owned()),
                );
            }
            None => out.push_str("(the runtime choice was not recorded)\n"),
        }
        out.push_str("\n## Upscaler and frame-generation libraries\n\n");
        out.push_str("| Library | File | Status | Location | Version |\n|---|---|---|---|---|\n");
        if self.libraries.is_empty() {
            out.push_str("| (none looked for) | | | | |\n");
        }
        for library in &self.libraries {
            let (status, location, version) = match library.status {
                LibraryStatus::Found => (
                    "found",
                    library.location.as_deref().unwrap_or("beside larp.exe"),
                    library
                        .version
                        .map(version_text)
                        .unwrap_or_else(|| "no version resource".to_owned()),
                ),
                LibraryStatus::Unreadable => (
                    "unreadable",
                    library.location.as_deref().unwrap_or("present"),
                    "not inspected".to_owned(),
                ),
                LibraryStatus::Missing => ("missing", "-", "-".to_owned()),
            };
            out.push_str(&format!(
                "| {} | {} | {} | {} | {} |\n",
                cell(library.library),
                cell(library.file),
                status,
                cell(location),
                cell(&version)
            ));
        }
        out.push_str("\n## Diagnostics\n\n");
        if self.diagnostics.is_empty() {
            out.push_str("No warnings: the capabilities the layer needs are present.\n");
        } else {
            for diagnostic in &self.diagnostics {
                out.push_str(&format!(
                    "- **{}**: {}\n",
                    diagnostic.level.to_ascii_uppercase(),
                    redact(&diagnostic.text)
                ));
            }
        }
        out
    }

    /// The report as one JSON object, ending in a newline.
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        out.push_str("{\n");
        let fields = vec![
            ("schema", Json::Num(SCHEMA)),
            ("generator", Json::Str("larp gpu-report".to_owned())),
            (
                "note",
                Json::Str(
                    "diagnostic report only; missing capabilities are listed, not enforced (the launch path owns the DXR fail-fast policy)"
                        .to_owned(),
                ),
            ),
            ("larp_version", Json::Str(self.larp_version.to_owned())),
            ("partial", Json::Bool(self.partial)),
            ("os", self.os_json()),
            (
                "adapter",
                self.adapter.as_ref().map(AdapterInfo::json).unwrap_or(Json::Null),
            ),
            (
                "adapters",
                Json::Arr(self.adapters.iter().map(AdapterSummary::json).collect()),
            ),
            (
                "features",
                self.features.as_ref().map(Features::json).unwrap_or(Json::Null),
            ),
            (
                "agility",
                self.agility.as_ref().map(AgilityRuntime::json).unwrap_or(Json::Null),
            ),
            (
                "agility_core_version",
                self.agility_core_version
                    .map(|v| Json::Str(version_text(v)))
                    .unwrap_or(Json::Null),
            ),
            (
                "libraries",
                Json::Arr(self.libraries.iter().map(LibraryInfo::json).collect()),
            ),
            (
                "diagnostics",
                Json::Arr(
                    self.diagnostics
                        .iter()
                        .map(|d| {
                            Json::obj(vec![
                                ("level", Json::Str(d.level.to_owned())),
                                ("text", Json::Str(redact(&d.text))),
                            ])
                        })
                        .collect(),
                ),
            ),
            (
                "failures",
                Json::Arr(
                    self.failures
                        .iter()
                        .map(|failure| {
                            Json::obj(vec![
                                ("stage", Json::Str(failure.stage.clone())),
                                ("reason", Json::Str(redact(&failure.reason))),
                            ])
                        })
                        .collect(),
                ),
            ),
        ];
        let count = fields.len();
        for (index, (key, value)) in fields.into_iter().enumerate() {
            out.push_str("  ");
            Json::Str(key.to_owned()).render_into(&mut out, 1);
            out.push_str(": ");
            value.render_into(&mut out, 1);
            if index + 1 < count {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("}\n");
        out
    }

    fn os_name(&self) -> String {
        let mut name = self.os.name.clone();
        if let Some(version) = &self.os.display_version {
            name.push_str(&format!(" ({version})"));
        }
        if let Some(build) = &self.os.build {
            match self.os.ubr {
                Some(ubr) => name.push_str(&format!(", build {build}.{ubr}")),
                None => name.push_str(&format!(", build {build}")),
            }
        }
        name.push_str(&format!(", {}", self.os.arch));
        name
    }

    fn os_json(&self) -> Json {
        Json::obj(vec![
            ("name", Json::Str(redact(&self.os.name))),
            (
                "display_version",
                self.os
                    .display_version
                    .clone()
                    .map(Json::Str)
                    .unwrap_or(Json::Null),
            ),
            (
                "build",
                self.os.build.clone().map(Json::Str).unwrap_or(Json::Null),
            ),
            (
                "ubr",
                self.os
                    .ubr
                    .map(|v| Json::Num(u64::from(v)))
                    .unwrap_or(Json::Null),
            ),
            ("arch", Json::Str(self.os.arch.to_owned())),
        ])
    }
}

impl Features {
    /// Queries the host device's tiers, collecting a failure per query that
    /// does not answer. The fields a failed query would fill are `None`; the
    /// caller marks the report partial.
    fn query(device: &ID3D12Device) -> (Self, Vec<ReportFailure>) {
        let mut failures = Vec::new();
        let levels = [
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_11_1,
            D3D_FEATURE_LEVEL_12_0,
            D3D_FEATURE_LEVEL_12_1,
            D3D_FEATURE_LEVEL_12_2,
        ];
        let mut level_query = D3D12_FEATURE_DATA_FEATURE_LEVELS {
            NumFeatureLevels: levels.len() as u32,
            pFeatureLevelsRequested: levels.as_ptr(),
            MaxSupportedFeatureLevel: D3D_FEATURE_LEVEL_11_0,
        };
        // SAFETY: a live device; writes `level_query` of the given size.
        let feature_level = match unsafe {
            device.CheckFeatureSupport(
                D3D12_FEATURE_FEATURE_LEVELS,
                (&raw mut level_query).cast(),
                size_of::<D3D12_FEATURE_DATA_FEATURE_LEVELS>() as u32,
            )
        } {
            Ok(()) => feature_level_text(level_query.MaxSupportedFeatureLevel.0),
            Err(error) => {
                failures.push(feature_failure("FEATURE_LEVELS", &error));
                "unknown".to_owned()
            }
        };

        let shader_model = shader_model(device, &mut failures);
        let options: Option<D3D12_FEATURE_DATA_D3D12_OPTIONS> = query(
            device,
            D3D12_FEATURE_D3D12_OPTIONS,
            "D3D12_OPTIONS",
            &mut failures,
        );
        let options1: Option<D3D12_FEATURE_DATA_D3D12_OPTIONS1> = query(
            device,
            D3D12_FEATURE_D3D12_OPTIONS1,
            "D3D12_OPTIONS1",
            &mut failures,
        );
        let options5: Option<D3D12_FEATURE_DATA_D3D12_OPTIONS5> = query(
            device,
            D3D12_FEATURE_D3D12_OPTIONS5,
            "D3D12_OPTIONS5",
            &mut failures,
        );
        let options7: Option<D3D12_FEATURE_DATA_D3D12_OPTIONS7> = query(
            device,
            D3D12_FEATURE_D3D12_OPTIONS7,
            "D3D12_OPTIONS7",
            &mut failures,
        );
        let options12: Option<D3D12_FEATURE_DATA_D3D12_OPTIONS12> = query(
            device,
            D3D12_FEATURE_D3D12_OPTIONS12,
            "D3D12_OPTIONS12",
            &mut failures,
        );
        let options16: Option<D3D12_FEATURE_DATA_D3D12_OPTIONS16> = query(
            device,
            D3D12_FEATURE_D3D12_OPTIONS16,
            "D3D12_OPTIONS16",
            &mut failures,
        );

        let features = Self {
            feature_level,
            shader_model,
            tiled_resources_tier: options.map(|o| o.TiledResourcesTier.0 as u32),
            raytracing_tier: options5.map(|o| o.RaytracingTier.0 as u32),
            mesh_shader_tier: options7.map(|o| o.MeshShaderTier.0 as u32),
            enhanced_barriers: options12.map(|o| o.EnhancedBarriersSupported.as_bool()),
            relaxed_format_casting: options12.map(|o| o.RelaxedFormatCastingSupported.as_bool()),
            gpu_upload_heap: options16.map(|o| o.GPUUploadHeapSupported.as_bool()),
            wave_lane_min: options1.map(|o| o.WaveLaneCountMin),
            wave_lane_max: options1.map(|o| o.WaveLaneCountMax),
        };
        (features, failures)
    }

    fn shader_model_text(&self) -> String {
        self.shader_model
            .map(|model| format!("{}.{}", model >> 4, model & 0xf))
            .unwrap_or_else(|| "unknown".to_owned())
    }

    fn json(&self) -> Json {
        Json::obj(vec![
            ("feature_level", Json::Str(self.feature_level.clone())),
            (
                "shader_model",
                self.shader_model
                    .map(|v| Json::Str(format!("{}.{}", v >> 4, v & 0xf)))
                    .unwrap_or(Json::Null),
            ),
            ("tiled_resources_tier", json_num(self.tiled_resources_tier)),
            ("raytracing_tier", json_num(self.raytracing_tier)),
            ("mesh_shader_tier", json_num(self.mesh_shader_tier)),
            ("enhanced_barriers", json_bool(self.enhanced_barriers)),
            (
                "relaxed_format_casting",
                json_bool(self.relaxed_format_casting),
            ),
            ("gpu_upload_heap", json_bool(self.gpu_upload_heap)),
            ("wave_lane_min", json_num(self.wave_lane_min)),
            ("wave_lane_max", json_num(self.wave_lane_max)),
        ])
    }
}

impl AdapterInfo {
    fn json(&self) -> Json {
        Json::obj(vec![
            ("description", Json::Str(redact(&self.description))),
            ("vendor_id", Json::Num(u64::from(self.vendor_id))),
            ("device_id", Json::Num(u64::from(self.device_id))),
            ("subsystem_id", Json::Num(u64::from(self.subsystem_id))),
            ("revision", Json::Num(u64::from(self.revision))),
            ("luid_high", Json::Num(u64::from(self.luid_high))),
            ("luid_low", Json::Num(u64::from(self.luid_low))),
            (
                "dedicated_video_memory",
                Json::Num(self.dedicated_video_memory),
            ),
            (
                "dedicated_system_memory",
                Json::Num(self.dedicated_system_memory),
            ),
            ("shared_system_memory", Json::Num(self.shared_system_memory)),
            (
                "driver_version",
                self.driver_version
                    .clone()
                    .map(Json::Str)
                    .unwrap_or(Json::Null),
            ),
            (
                "driver_date",
                self.driver_date
                    .clone()
                    .map(Json::Str)
                    .unwrap_or(Json::Null),
            ),
            (
                "bar1_bytes",
                self.bar1_bytes.map(Json::Num).unwrap_or(Json::Null),
            ),
        ])
    }
}

impl AgilityRuntime {
    fn json(&self) -> Json {
        Json::obj(vec![
            (
                "requested_sdk_version",
                Json::Num(u64::from(self.requested_sdk_version)),
            ),
            (
                "system_sdk_version",
                Json::Num(u64::from(self.system_sdk_version)),
            ),
            ("source", Json::Str(redact(&self.source))),
        ])
    }
}

impl AdapterSummary {
    fn json(&self) -> Json {
        Json::obj(vec![
            ("description", Json::Str(redact(&self.description))),
            ("vendor_id", Json::Num(u64::from(self.vendor_id))),
            ("device_id", Json::Num(u64::from(self.device_id))),
        ])
    }
}

impl LibraryInfo {
    fn json(&self) -> Json {
        Json::obj(vec![
            ("library", Json::Str(self.library.to_owned())),
            ("file", Json::Str(self.file.to_owned())),
            ("status", Json::Str(self.status.json().to_owned())),
            (
                "location",
                self.location.clone().map(Json::Str).unwrap_or(Json::Null),
            ),
            (
                "version",
                self.version
                    .map(|v| Json::Str(version_text(v)))
                    .unwrap_or(Json::Null),
            ),
        ])
    }
}

impl LibraryStatus {
    fn json(self) -> &'static str {
        match self {
            Self::Found => "found",
            Self::Unreadable => "unreadable",
            Self::Missing => "missing",
        }
    }
}

/// A minimal JSON tree, rendered with two-space indentation in a fixed field
/// order (no maps, nothing to reorder).
enum Json {
    Null,
    Bool(bool),
    Num(u64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Vec<(&'static str, Json)>),
}

impl Json {
    fn obj(fields: Vec<(&'static str, Json)>) -> Self {
        Self::Obj(fields)
    }

    fn render_into(&self, out: &mut String, indent: usize) {
        match self {
            Self::Null => out.push_str("null"),
            Self::Bool(value) => out.push_str(if *value { "true" } else { "false" }),
            Self::Num(value) => out.push_str(&value.to_string()),
            Self::Str(value) => json_string(out, value),
            Self::Arr(items) => {
                if items.is_empty() {
                    out.push_str("[]");
                    return;
                }
                out.push_str("[\n");
                for (index, item) in items.iter().enumerate() {
                    push_indent(out, indent + 1);
                    item.render_into(out, indent + 1);
                    if index + 1 < items.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                push_indent(out, indent);
                out.push(']');
            }
            Self::Obj(fields) => {
                if fields.is_empty() {
                    out.push_str("{}");
                    return;
                }
                out.push_str("{\n");
                for (index, (key, value)) in fields.iter().enumerate() {
                    push_indent(out, indent + 1);
                    json_string(out, key);
                    out.push_str(": ");
                    value.render_into(out, indent + 1);
                    if index + 1 < fields.len() {
                        out.push(',');
                    }
                    out.push('\n');
                }
                push_indent(out, indent);
                out.push('}');
            }
        }
    }
}

fn push_indent(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str("  ");
    }
}

fn json_string(out: &mut String, value: &str) {
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if (ch as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
}

/// Replaces absolute profile roots with `<profile>`: `\Users\<name>`, `/Users/<name>`
/// and `/home/<name>`, and the process' own `USERNAME`, `USERDOMAIN` and
/// `COMPUTERNAME` (as `<domain>` and `<host>`) wherever they appear. The report
/// never collects hostnames, serial numbers or machine GUIDs in the first
/// place; this is a second line of defence for error messages and adapter
/// names from drivers. The name match ignores case for ASCII letters only: a
/// non-ASCII account or host name is found only in the case it is set in.
pub fn redact(text: &str) -> String {
    let mut out = redact_user_paths(text);
    // Windows local accounts may use the same value for USERNAME and USERDOMAIN.
    // Replace the more identifying host/domain values first so their labels survive.
    out = redact_variable(&out, "COMPUTERNAME", "<host>");
    out = redact_variable(&out, "USERDOMAIN", "<domain>");
    out = redact_variable(&out, "USERNAME", "<user>");
    out
}

#[cfg(test)]
thread_local! {
    static TEST_REDACTION_VALUES: std::cell::RefCell<Option<[String; 3]>> =
        const { std::cell::RefCell::new(None) };
}

fn redact_variable(text: &str, name: &str, placeholder: &str) -> String {
    #[cfg(test)]
    let test_value = TEST_REDACTION_VALUES.with(|values| {
        values.borrow().as_ref().and_then(|values| match name {
            "COMPUTERNAME" => Some(values[0].clone()),
            "USERDOMAIN" => Some(values[1].clone()),
            "USERNAME" => Some(values[2].clone()),
            _ => None,
        })
    });
    #[cfg(not(test))]
    let test_value: Option<String> = None;

    let value = test_value.or_else(|| std::env::var(name).ok());
    value.map_or_else(
        || text.to_owned(),
        |value| redact_identifier(text, value.trim(), placeholder),
    )
}

fn redact_identifier(text: &str, identifier: &str, placeholder: &str) -> String {
    let identifier = identifier.trim();
    if identifier.is_empty() {
        return text.to_owned();
    }

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0;
    while let Some(range) = find_ascii_case_insensitive(text, identifier, cursor) {
        let before = text[..range.start].chars().next_back();
        let after = text[range.end..].chars().next();
        let bounded = before.map_or(true, |ch| !is_identifier_char(ch))
            && after.map_or(true, |ch| !is_identifier_char(ch));
        if bounded {
            out.push_str(&text[cursor..range.start]);
            out.push_str(placeholder);
            cursor = range.end;
        } else {
            let next = text[range.start..].chars().next().map_or(1, char::len_utf8);
            out.push_str(&text[cursor..range.start + next]);
            cursor = range.start + next;
        }
    }
    out.push_str(&text[cursor..]);
    out
}

fn find_ascii_case_insensitive(
    text: &str,
    needle: &str,
    from: usize,
) -> Option<std::ops::Range<usize>> {
    text.get(from..)?.char_indices().find_map(|(offset, _)| {
        let start = from + offset;
        let end = start.checked_add(needle.len())?;
        (end <= text.len()
            && text.is_char_boundary(end)
            && text[start..end].eq_ignore_ascii_case(needle))
        .then_some(start..end)
    })
}

/// A `.` is not part of an identifier: `PC.` ends a sentence and
/// `desktop-x.corp.example.com` qualifies a host name. A name that itself
/// contains a dot still matches, as the dot is inside the searched text.
fn is_identifier_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '-')
}

fn redact_user_paths(text: &str) -> String {
    // `\home\` is a Linux home seen through Wine's `Z:` drive.
    const MARKERS: [&str; 4] = [r"\users\", "/users/", "/home/", r"\home\"];
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while at < text.len() {
        let found = MARKERS
            .iter()
            .filter_map(|marker| lower[at..].find(marker).map(|offset| (offset, *marker)))
            .min_by_key(|(offset, _)| *offset);
        let Some((offset, marker)) = found else {
            out.push_str(&text[at..]);
            break;
        };
        let marker_len = marker.len();
        let start = at + offset;
        // Only a `\\` in the text not yet consumed (after `at`) and in the
        // same token as the marker (no whitespace between) is this path's
        // UNC prefix; an earlier one belongs to another path.
        let mut path_start = text[at..start]
            .rfind("\\\\")
            .map(|unc| at + unc)
            .filter(|&unc| {
                !text[unc..start].contains(char::is_whitespace)
                    && (unc == 0
                        || text[..unc]
                            .chars()
                            .next_back()
                            .is_some_and(|ch| !is_identifier_char(ch)))
            })
            .unwrap_or(start);
        // Any marker: `C:/Users/` and Wine's `Z:\home\` carry a drive too.
        if start >= at + 2
            && text.as_bytes()[start - 1] == b':'
            && text.as_bytes()[start - 2].is_ascii_alphabetic()
        {
            path_start = start - 2;
            // Checked slicing: the bytes before a drive letter can be inside
            // a multi-byte character.
            if path_start >= at + 4 && text.get(path_start - 4..path_start) == Some(r"\\?\") {
                path_start -= 4;
            }
        }
        out.push_str(&text[at..path_start]);
        let mut end = start + marker_len;
        while end < text.len()
            && !matches!(
                text.as_bytes()[end],
                b'\\' | b'/' | b'"' | b'\'' | b'\n' | b'\r'
            )
        {
            end += 1;
        }
        out.push_str("<profile>");
        at = end;
    }
    out
}

/// A version as `major.minor.build.revision`.
pub fn version_text(version: [u16; 4]) -> String {
    format!(
        "{}.{}.{}.{}",
        version[0], version[1], version[2], version[3]
    )
}

fn row(out: &mut String, field: &str, value: &str) {
    out.push_str(&format!("| {} | {} |\n", cell(field), cell(&redact(value))));
}

fn cell(value: &str) -> String {
    value.replace('|', "\\|").replace(['\r', '\n'], " ")
}

/// A value whose query failed.
const UNAVAILABLE: &str = "unavailable (query failed)";

fn known<T>(value: Option<T>, text: impl Fn(T) -> String) -> String {
    value.map_or_else(|| UNAVAILABLE.to_owned(), text)
}

fn json_num(value: Option<u32>) -> Json {
    value.map_or(Json::Null, |v| Json::Num(u64::from(v)))
}

fn json_bool(value: Option<bool>) -> Json {
    value.map_or(Json::Null, Json::Bool)
}

fn yes_no(value: bool) -> String {
    if value {
        "yes".to_owned()
    } else {
        "no".to_owned()
    }
}

fn tier_text(tier: u32) -> String {
    if tier == 0 {
        "not supported".to_owned()
    } else {
        format!("{}.{}", tier / 10, tier % 10)
    }
}

fn plain_tier_text(tier: u32) -> String {
    if tier == 0 {
        "not supported".to_owned()
    } else {
        tier.to_string()
    }
}

fn feature_level_text(level: i32) -> String {
    match level {
        0xb000 => "11_0",
        0xb100 => "11_1",
        0xc000 => "12_0",
        0xc100 => "12_1",
        0xc200 => "12_2",
        _ => return format!("{level:#x}"),
    }
    .to_owned()
}

fn size_text(bytes: u64) -> String {
    let mib = bytes >> 20;
    if bytes >= (1 << 30) {
        format!("{mib} MiB ({:.1} GiB)", bytes as f64 / (1u64 << 30) as f64)
    } else {
        format!("{mib} MiB")
    }
}

/// The models asked for, newest first. Older runtimes reject unknown model
/// values; falling straight from 6.9 to 6.0 would under-report devices that
/// support an intermediate model such as 6.7 or 6.8.
const SHADER_MODELS: [D3D_SHADER_MODEL; 10] = [
    D3D_SHADER_MODEL_6_9,
    D3D_SHADER_MODEL_6_8,
    D3D_SHADER_MODEL_6_7,
    D3D_SHADER_MODEL_6_6,
    D3D_SHADER_MODEL_6_5,
    D3D_SHADER_MODEL_6_4,
    D3D_SHADER_MODEL_6_3,
    D3D_SHADER_MODEL_6_2,
    D3D_SHADER_MODEL_6_1,
    D3D_SHADER_MODEL_6_0,
];

fn shader_model(device: &ID3D12Device, failures: &mut Vec<ReportFailure>) -> Option<u32> {
    shader_model_with(
        |requested| {
            let mut query = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: requested,
            };
            // SAFETY: writes `query` of the given size.
            unsafe {
                device.CheckFeatureSupport(
                    D3D12_FEATURE_SHADER_MODEL,
                    (&raw mut query).cast(),
                    size_of::<D3D12_FEATURE_DATA_SHADER_MODEL>() as u32,
                )
            }
            .map(|()| query.HighestShaderModel.0 as u32)
        },
        failures,
    )
}

/// [`shader_model`] with the device query passed in, so the step-down order
/// can be tested without a device.
fn shader_model_with(
    mut query: impl FnMut(D3D_SHADER_MODEL) -> windows::core::Result<u32>,
    failures: &mut Vec<ReportFailure>,
) -> Option<u32> {
    let mut last_error = None;
    for requested in SHADER_MODELS {
        match query(requested) {
            Ok(model) => return Some(model),
            Err(error) => last_error = Some(error),
        }
    }
    if let Some(error) = last_error {
        failures.push(feature_failure("SHADER_MODEL", &error));
    }
    None
}

/// One feature query, with its failure recorded instead of silently
/// defaulting. A failed query gives `None`, never D3D12's default values;
/// the report is marked partial and names the stage.
fn query<T: Default>(
    device: &ID3D12Device,
    feature: D3D12_FEATURE,
    name: &'static str,
    failures: &mut Vec<ReportFailure>,
) -> Option<T> {
    let mut value = T::default();
    // SAFETY: a live device; writes `value` of the given size.
    match unsafe {
        device.CheckFeatureSupport(feature, (&raw mut value).cast(), size_of::<T>() as u32)
    } {
        Ok(()) => Some(value),
        Err(error) => {
            failures.push(feature_failure(name, &error));
            None
        }
    }
}

fn feature_failure(name: &str, error: &windows::core::Error) -> ReportFailure {
    ReportFailure {
        stage: format!("feature query {name}"),
        reason: error.to_string(),
    }
}

/// Every hardware adapter DXGI enumerates, in the order the host would
/// prefer them. Software and remote adapters are left out. `Err` is a
/// failure stage the report still shows (factory unavailable, or none).
fn enumerate_adapters() -> Result<Vec<AdapterSummary>, String> {
    // SAFETY: plain DXGI enumeration with valid descriptions.
    unsafe {
        let factory = CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0))
            .map_err(|error| format!("DXGI factory unavailable: {error}"))?;
        let mut adapters = Vec::new();
        let mut index = 0u32;
        loop {
            let Ok(adapter) = factory.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                index,
                DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
            ) else {
                break;
            };
            index += 1;
            let Ok(desc) = adapter.GetDesc1() else {
                continue;
            };
            if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            adapters.push(AdapterSummary {
                description: adapter_name(&desc),
                vendor_id: desc.VendorId,
                device_id: desc.DeviceId,
            });
        }
        if adapters.is_empty() {
            return Err("DXGI reports no hardware adapter".to_owned());
        }
        Ok(adapters)
    }
}

/// The live probe: enumerate adapters first (so a failed device still names
/// the hardware), then the host device, then its feature queries. Failures
/// are collected, never returned.
fn probe() -> Probe {
    let mut failures = Vec::new();
    let adapters = match enumerate_adapters() {
        Ok(adapters) => adapters,
        Err(reason) => {
            failures.push(ReportFailure {
                stage: "adapter enumeration".to_owned(),
                reason,
            });
            Vec::new()
        }
    };
    match open_device() {
        Ok((device, desc, adapter3)) => {
            let adapter = adapter_info(&device, &desc, adapter3.as_ref());
            let (features, feature_failures) = Features::query(&device);
            failures.extend(feature_failures);
            Probe {
                adapters,
                adapter: Some(adapter),
                features: Some(features),
                failures,
            }
        }
        Err(reason) => {
            failures.push(ReportFailure {
                stage: "device creation".to_owned(),
                reason,
            });
            Probe {
                adapters,
                adapter: None,
                features: None,
                failures,
            }
        }
    }
}

type Device = (ID3D12Device, DXGI_ADAPTER_DESC1, Option<IDXGIAdapter3>);

/// The device a run would get (`crate::host::create_host_device`), then the
/// adapter that device names by LUID. Reusing the host selection keeps this
/// report on the same adapter, including its enhanced-barriers fallback.
fn open_device() -> Result<Device, String> {
    let device = unsafe { crate::host::create_host_device() }.map_err(|error| error.to_string())?;
    // SAFETY: a live device and a plain DXGI query.
    let luid = unsafe { device.GetAdapterLuid() };
    let (desc, adapter3) = adapter_for_luid(luid);
    Ok((device, desc, adapter3))
}

/// The adapter named by `luid`, or a synthetic description carrying only the
/// LUID if DXGI does not name it (the device still knows the LUID).
fn adapter_for_luid(luid: LUID) -> (DXGI_ADAPTER_DESC1, Option<IDXGIAdapter3>) {
    // SAFETY: plain DXGI factory and adapter queries.
    unsafe {
        let found = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))
            .and_then(|factory| factory.EnumAdapterByLuid::<IDXGIAdapter1>(luid))
            .ok();
        match found {
            Some(adapter) => (
                adapter.GetDesc1().unwrap_or(DXGI_ADAPTER_DESC1 {
                    AdapterLuid: luid,
                    ..Default::default()
                }),
                adapter.cast::<IDXGIAdapter3>().ok(),
            ),
            None => (
                DXGI_ADAPTER_DESC1 {
                    AdapterLuid: luid,
                    ..Default::default()
                },
                None,
            ),
        }
    }
}

fn adapter_info(
    device: &ID3D12Device,
    desc: &DXGI_ADAPTER_DESC1,
    adapter: Option<&IDXGIAdapter3>,
) -> AdapterInfo {
    let description = adapter_name(desc);
    // SAFETY: a live adapter and device; both calls are plain queries.
    let driver_version = unsafe {
        adapter
            .and_then(|adapter| adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok())
            .and_then(driver_version_text)
    };
    let driver_date = driver_date_for(&description);
    AdapterInfo {
        description,
        vendor_id: desc.VendorId,
        device_id: desc.DeviceId,
        subsystem_id: desc.SubSysId,
        revision: desc.Revision,
        luid_high: desc.AdapterLuid.HighPart as u32,
        luid_low: desc.AdapterLuid.LowPart,
        dedicated_video_memory: desc.DedicatedVideoMemory as u64,
        dedicated_system_memory: desc.DedicatedSystemMemory as u64,
        shared_system_memory: desc.SharedSystemMemory as u64,
        driver_version,
        driver_date,
        bar1_bytes: crate::nvapi::bar1_bytes(device),
    }
}

fn adapter_name(desc: &DXGI_ADAPTER_DESC1) -> String {
    let end = desc
        .Description
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..end]);
    if name.is_empty() {
        "(unnamed adapter)".to_owned()
    } else {
        name
    }
}

/// The driver package version out of `CheckInterfaceSupport`'s packed
/// `LARGE_INTEGER`: four 16-bit components, high first.
fn driver_version_text(version: i64) -> Option<String> {
    let version = version as u64;
    (version != 0 && version != u64::MAX).then(|| {
        format!(
            "{}.{}.{}.{}",
            (version >> 48) & 0xffff,
            (version >> 32) & 0xffff,
            (version >> 16) & 0xffff,
            version & 0xffff
        )
    })
}

/// The `DriverDateData` (a `FILETIME`) of the display-class registry entry
/// whose `DriverDesc` is `description`; none without an exact match (another
/// entry can be another adapter, such as a laptop's integrated GPU). Read-only.
fn driver_date_for(description: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_ROUTINE_FLAGS, RRF_RT_REG_BINARY, RRF_RT_REG_SZ,
        RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW,
    };
    const CLASS: &str =
        r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";

    /// # Safety
    ///
    /// `key` is an open registry key and `data` points to `*size` writable
    /// bytes (or is null with `*size` zero).
    unsafe fn read(
        key: HKEY,
        subkey: &str,
        value: &str,
        flags: REG_ROUTINE_FLAGS,
        data: *mut c_void,
        size: &mut u32,
    ) -> u32 {
        let subkey = wide(subkey);
        let value = wide(value);
        // SAFETY: terminated strings and `size` bytes of writable `data`.
        unsafe {
            RegGetValueW(
                key,
                subkey.as_ptr(),
                value.as_ptr(),
                flags,
                std::ptr::null_mut(),
                data,
                size,
            )
        }
    }

    let class = wide(CLASS);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: a terminated class path and a place for the handle.
    if unsafe { RegOpenKeyExW(HKEY_LOCAL_MACHINE, class.as_ptr(), 0, KEY_READ, &mut key) } != 0 {
        return None;
    }
    for index in 0..64u32 {
        let mut name = [0u16; 256];
        let mut len = name.len() as u32;
        // SAFETY: a buffer of the length given; no class or time out.
        let status = unsafe {
            RegEnumKeyExW(
                key,
                index,
                name.as_mut_ptr(),
                &mut len,
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            break;
        }
        let subkey = String::from_utf16_lossy(&name[..len as usize]);
        if !subkey.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        let mut date = [0u8; 8];
        let mut size = date.len() as u32;
        // SAFETY: eight bytes of writable data.
        if unsafe {
            read(
                key,
                &subkey,
                "DriverDateData",
                RRF_RT_REG_BINARY,
                date.as_mut_ptr().cast(),
                &mut size,
            )
        } != 0
            || size != date.len() as u32
        {
            continue;
        }
        let filetime = u64::from_le_bytes(date);
        if filetime == 0 {
            continue;
        }
        let Some(date_text) = filetime_date(filetime) else {
            continue;
        };
        let mut desc = [0u16; 256];
        let mut desc_size = (desc.len() * 2) as u32;
        // SAFETY: a buffer of `desc_size` bytes.
        let has_desc = unsafe {
            read(
                key,
                &subkey,
                "DriverDesc",
                RRF_RT_REG_SZ,
                desc.as_mut_ptr().cast(),
                &mut desc_size,
            )
        } == 0;
        let desc_text = if has_desc {
            let end = desc
                .iter()
                .position(|&unit| unit == 0)
                .unwrap_or(desc.len());
            String::from_utf16_lossy(&desc[..end])
        } else {
            String::new()
        };
        if desc_text.eq_ignore_ascii_case(description) {
            // SAFETY: the handle opened above.
            unsafe { RegCloseKey(key) };
            return Some(date_text);
        }
    }
    // SAFETY: the handle opened above.
    unsafe { RegCloseKey(key) };
    None
}

/// A `FILETIME` (100 ns steps since 1601-01-01 UTC) as `YYYY-MM-DD`.
fn filetime_date(filetime: u64) -> Option<String> {
    const UNIX_EPOCH: u64 = 116_444_736_000_000_000;
    let seconds = filetime.checked_sub(UNIX_EPOCH)? / 10_000_000;
    let days = (seconds / 86_400) as i64;
    let (year, month, day) = civil_from_days(days);
    (1601..=9999)
        .contains(&year)
        .then(|| format!("{year:04}-{month:02}-{day:02}"))
}

/// Days since 1970-01-01 to a civil date (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let days = days + 719_468;
    let era = if days >= 0 { days } else { days - 146_096 } / 146_097;
    let day_of_era = (days - era * 146_097) as u64;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era as i64 + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_part + 2) / 5 + 1) as u32;
    let month = if month_part < 10 {
        month_part + 3
    } else {
        month_part - 9
    } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn os_info() -> OsInfo {
    use windows_sys::Win32::System::Registry::{
        HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
    };
    const CURRENT_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

    fn read_u32(key: &str, value: &str) -> Option<u32> {
        let key = wide(key);
        let value = wide(value);
        let mut data = 0u32;
        let mut size = size_of::<u32>() as u32;
        // SAFETY: a four-byte out value of the size given.
        let status = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&raw mut data).cast(),
                &mut size,
            )
        };
        (status == 0).then_some(data)
    }

    let product = reg_string(CURRENT_VERSION, "ProductName");
    let build = reg_string(CURRENT_VERSION, "CurrentBuildNumber");
    let ubr = read_u32(CURRENT_VERSION, "UBR");
    let display_version = reg_string(CURRENT_VERSION, "DisplayVersion");
    let major = read_u32(CURRENT_VERSION, "CurrentMajorVersionNumber");
    let name = {
        let edition = product.unwrap_or_else(|| "Windows".to_owned());
        let windows_11 = build
            .as_deref()
            .and_then(|build| build.parse::<u32>().ok())
            .is_some_and(|build| build >= 22_000)
            || major.is_some_and(|major| major >= 11);
        if windows_11 && edition.starts_with("Windows 10") {
            format!("Windows 11{}", &edition["Windows 10".len()..])
        } else {
            edition
        }
    };
    OsInfo {
        name,
        display_version,
        build,
        ubr,
        arch: std::env::consts::ARCH,
    }
}

fn reg_string(key: &str, value: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
    let key = wide(key);
    let value = wide(value);
    let mut buffer = vec![0u16; 512];
    let mut bytes = (buffer.len() * 2) as u32;
    // SAFETY: terminated strings and a buffer of `bytes` bytes.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != 0 {
        return None;
    }
    let len = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..len]))
}

/// The upscaler/frame-generation files `larp` knows, looked for in the
/// executable's folder and the folders it loads them from (`dlss\`,
/// `streamline\`, `fsr\`, `dittosr\`). Relative names only.
fn libraries_beside(exe_dir: Option<&Path>) -> Vec<LibraryInfo> {
    const FILES: [(&str, &str); 13] = [
        ("DLSS super resolution", "nvngx_dlss.dll"),
        ("DLSS frame generation", "nvngx_dlssg.dll"),
        ("NGX core", "_nvngx.dll"),
        ("NGX core (alternate name)", "nvngx.dll"),
        ("FSR loader", "amd_fidelityfx_loader_dx12.dll"),
        ("FSR upscaler", "amd_fidelityfx_upscaler_dx12.dll"),
        (
            "FSR frame generation",
            "amd_fidelityfx_framegeneration_dx12.dll",
        ),
        (
            "FidelityFX runtime (FSR / DittoSR)",
            "amd_fidelityfx_dx12.dll",
        ),
        ("Streamline interposer", "sl.interposer.dll"),
        ("Streamline common", "sl.common.dll"),
        ("Streamline DLSS-G", "sl.dlss_g.dll"),
        ("Streamline Reflex", "sl.reflex.dll"),
        ("Streamline PCL", "sl.pcl.dll"),
    ];
    const FOLDERS: [&str; 5] = ["", "dlss", "streamline", "fsr", "dittosr"];
    let Some(exe_dir) = exe_dir else {
        return FILES
            .iter()
            .map(|&(library, file)| LibraryInfo {
                library,
                file,
                status: LibraryStatus::Missing,
                location: None,
                version: None,
            })
            .collect();
    };
    FILES
        .iter()
        .map(|&(library, file)| {
            for folder in FOLDERS {
                let path: PathBuf = if folder.is_empty() {
                    exe_dir.join(file)
                } else {
                    exe_dir.join(folder).join(file)
                };
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        return LibraryInfo {
                            library,
                            file,
                            status: LibraryStatus::Found,
                            location: Some(if folder.is_empty() {
                                "beside larp.exe".to_owned()
                            } else {
                                format!("{folder}\\")
                            }),
                            version: crate::dlssfg::file_version(&bytes),
                        };
                    }
                    // Not in this folder: the next one may have it.
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                    // Present but locked, denied or not a file: naming it as
                    // missing would hide a file larp itself might load.
                    Err(_) => {
                        return LibraryInfo {
                            library,
                            file,
                            status: LibraryStatus::Unreadable,
                            location: Some(if folder.is_empty() {
                                "beside larp.exe".to_owned()
                            } else {
                                format!("{folder}\\")
                            }),
                            version: None,
                        };
                    }
                }
            }
            LibraryInfo {
                library,
                file,
                status: LibraryStatus::Missing,
                location: None,
                version: None,
            }
        })
        .collect()
}

fn diagnostics(
    adapter: Option<&AdapterInfo>,
    features: Option<&Features>,
    agility: Option<&AgilityRuntime>,
    libraries: &[LibraryInfo],
) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    let warn = |out: &mut Vec<Diagnostic>, text: String| {
        out.push(Diagnostic {
            level: "warn",
            text,
        })
    };
    let info = |out: &mut Vec<Diagnostic>, text: String| {
        out.push(Diagnostic {
            level: "info",
            text,
        })
    };
    let unreadable = |out: &mut Vec<Diagnostic>| {
        for library in libraries
            .iter()
            .filter(|library| library.status == LibraryStatus::Unreadable)
        {
            warn(
                out,
                format!(
                    "{} ({}) is present in {} but could not be read; its version is unknown",
                    library.file,
                    library.library,
                    library.location.as_deref().unwrap_or("a searched folder")
                ),
            );
        }
    };
    if let Some(features) = features {
        // A failed query (`None`) is reported under Failures, not as a
        // missing capability.
        if let Some(tier) = features.raytracing_tier
            && tier < D3D12_RAYTRACING_TIER_1_1.0 as u32
        {
            warn(
                &mut out,
                format!(
                    "raytracing tier is {}; the layer's ray tracing path expects DXR 1.1 (inline ray queries and the tier-1.1 vertex formats). \
                     This is a diagnostic only: the launch path owns the runtime DXR fail-fast policy",
                    tier_text(tier)
                ),
            );
        }
        match features.shader_model {
            Some(model) if model < 102 => warn(
                &mut out,
                format!(
                    "highest shader model is {}.{}; 6.6 or newer is needed by the layer's translated shaders",
                    model >> 4,
                    model & 0xf
                ),
            ),
            None => warn(&mut out, "the device reports no shader model".to_owned()),
            _ => {}
        }
        if features.enhanced_barriers == Some(false) {
            warn(
                &mut out,
                "D3D12 enhanced barriers are not supported (D3D12_OPTIONS12.EnhancedBarriersSupported); the host device needs them"
                    .to_owned(),
            );
        }
        if features.gpu_upload_heap == Some(false) {
            info(
                &mut out,
                "GPU upload heaps are not supported (D3D12_OPTIONS16.GPUUploadHeapSupported); uploads go through system memory"
                    .to_owned(),
            );
        }
        if features.mesh_shader_tier == Some(0) {
            info(
                &mut out,
                "mesh shaders are not supported by this device".to_owned(),
            );
        }
    }
    if let Some(adapter) = adapter
        && adapter
            .bar1_bytes
            .is_some_and(|bytes| bytes <= crate::nvapi::MIN_EXPANDED_BAR_BYTES)
    {
        info(
            &mut out,
            "BAR1 is 256 MiB or less (Resizable BAR is off); NVAPI's CPU-visible VRAM path cannot help".to_owned(),
        );
    }
    if let Some(agility) = agility {
        if agility.requested_sdk_version == agility.system_sdk_version {
            info(
                &mut out,
                format!(
                    "using the system D3D12 runtime (SDK version {}); {}",
                    agility.system_sdk_version, agility.source
                ),
            );
        } else {
            info(
                &mut out,
                format!(
                    "asking Windows for Agility SDK version {} (system runtime is {}); {}",
                    agility.requested_sdk_version, agility.system_sdk_version, agility.source
                ),
            );
        }
    }
    let found = libraries
        .iter()
        .filter(|library| library.status == LibraryStatus::Found)
        .count();
    let unreadable_count = libraries
        .iter()
        .filter(|library| library.status == LibraryStatus::Unreadable)
        .count();
    info(
        &mut out,
        if unreadable_count == 0 {
            format!(
                "{found} of {} upscaler/frame-generation library files found beside larp.exe",
                libraries.len()
            )
        } else {
            format!(
                "{found} of {} upscaler/frame-generation library files found beside larp.exe; {unreadable_count} present but unreadable",
                libraries.len()
            )
        },
    );
    unreadable(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small JSON reader for the report shape: enough to prove every
    /// fixture is syntactically valid and to inspect strings after escapes.
    #[derive(Debug)]
    #[allow(dead_code)]
    enum JsonValue {
        Null,
        Bool(bool),
        Number,
        String(String),
        Array(Vec<JsonValue>),
        Object(Vec<(String, JsonValue)>),
    }

    struct JsonParser<'a> {
        text: &'a str,
        at: usize,
    }

    fn parse_json(text: &str) -> Result<JsonValue, String> {
        let mut parser = JsonParser { text, at: 0 };
        parser.ws();
        let value = parser.value()?;
        parser.ws();
        if parser.at != text.len() {
            return Err(format!("trailing data at byte {}", parser.at));
        }
        Ok(value)
    }

    fn json_strings(value: &JsonValue) -> Vec<String> {
        let mut out = Vec::new();
        collect_json_strings(value, &mut out);
        out
    }

    fn collect_json_strings(value: &JsonValue, out: &mut Vec<String>) {
        match value {
            JsonValue::String(text) => out.push(text.clone()),
            JsonValue::Array(items) => items
                .iter()
                .for_each(|item| collect_json_strings(item, out)),
            JsonValue::Object(fields) => {
                for (key, value) in fields {
                    out.push(key.clone());
                    collect_json_strings(value, out);
                }
            }
            JsonValue::Null | JsonValue::Bool(_) | JsonValue::Number => {}
        }
    }

    impl<'a> JsonParser<'a> {
        fn peek(&self) -> Option<char> {
            self.text[self.at..].chars().next()
        }

        fn bump(&mut self) -> Option<char> {
            let ch = self.peek()?;
            self.at += ch.len_utf8();
            Some(ch)
        }

        fn ws(&mut self) {
            while matches!(self.peek(), Some(' ' | '\n' | '\r' | '\t')) {
                self.bump();
            }
        }

        fn value(&mut self) -> Result<JsonValue, String> {
            self.ws();
            match self.peek() {
                Some('{') => self.object(),
                Some('[') => self.array(),
                Some('"') => Ok(JsonValue::String(self.string()?)),
                Some('t') => {
                    self.literal("true")?;
                    Ok(JsonValue::Bool(true))
                }
                Some('f') => {
                    self.literal("false")?;
                    Ok(JsonValue::Bool(false))
                }
                Some('n') => {
                    self.literal("null")?;
                    Ok(JsonValue::Null)
                }
                Some(ch) if ch == '-' || ch.is_ascii_digit() => self.number(),
                other => Err(format!("unexpected {other:?} at byte {}", self.at)),
            }
        }

        fn object(&mut self) -> Result<JsonValue, String> {
            self.bump();
            let mut fields = Vec::new();
            self.ws();
            if self.peek() == Some('}') {
                self.bump();
                return Ok(JsonValue::Object(fields));
            }
            loop {
                self.ws();
                let key = self.string()?;
                self.ws();
                if self.bump() != Some(':') {
                    return Err(format!("expected ':' at byte {}", self.at));
                }
                fields.push((key, self.value()?));
                self.ws();
                match self.bump() {
                    Some(',') => continue,
                    Some('}') => return Ok(JsonValue::Object(fields)),
                    other => return Err(format!("expected ',' or '}}', got {other:?}")),
                }
            }
        }

        fn array(&mut self) -> Result<JsonValue, String> {
            self.bump();
            let mut items = Vec::new();
            self.ws();
            if self.peek() == Some(']') {
                self.bump();
                return Ok(JsonValue::Array(items));
            }
            loop {
                items.push(self.value()?);
                self.ws();
                match self.bump() {
                    Some(',') => continue,
                    Some(']') => return Ok(JsonValue::Array(items)),
                    other => return Err(format!("expected ',' or ']', got {other:?}")),
                }
            }
        }

        fn string(&mut self) -> Result<String, String> {
            if self.bump() != Some('"') {
                return Err(format!("expected string at byte {}", self.at));
            }
            let mut out = String::new();
            loop {
                let ch = self
                    .bump()
                    .ok_or_else(|| "unterminated string".to_owned())?;
                match ch {
                    '"' => return Ok(out),
                    '\\' => {
                        let escaped = self
                            .bump()
                            .ok_or_else(|| "unterminated escape".to_owned())?;
                        match escaped {
                            '"' | '\\' | '/' => out.push(escaped),
                            'b' => out.push('\u{8}'),
                            'f' => out.push('\u{c}'),
                            'n' => out.push('\n'),
                            'r' => out.push('\r'),
                            't' => out.push('\t'),
                            'u' => {
                                let mut code = 0u32;
                                for _ in 0..4 {
                                    let digit = self
                                        .bump()
                                        .and_then(|d| d.to_digit(16))
                                        .ok_or_else(|| "bad \\u escape".to_owned())?;
                                    code = code * 16 + digit;
                                }
                                out.push(
                                    char::from_u32(code)
                                        .ok_or_else(|| "bad code point".to_owned())?,
                                );
                            }
                            other => return Err(format!("bad escape \\{other}")),
                        }
                    }
                    ch if (ch as u32) < 0x20 => {
                        return Err("raw control character in string".to_owned());
                    }
                    ch => out.push(ch),
                }
            }
        }

        fn number(&mut self) -> Result<JsonValue, String> {
            if self.peek() == Some('-') {
                self.bump();
            }
            let mut digits = 0;
            while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                self.bump();
                digits += 1;
            }
            if digits == 0 {
                return Err(format!("bad number at byte {}", self.at));
            }
            if self.peek() == Some('.') {
                self.bump();
                let mut fraction = 0;
                while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                    self.bump();
                    fraction += 1;
                }
                if fraction == 0 {
                    return Err("bad fraction".to_owned());
                }
            }
            if matches!(self.peek(), Some('e' | 'E')) {
                self.bump();
                if matches!(self.peek(), Some('+' | '-')) {
                    self.bump();
                }
                let mut exponent = 0;
                while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
                    self.bump();
                    exponent += 1;
                }
                if exponent == 0 {
                    return Err("bad exponent".to_owned());
                }
            }
            Ok(JsonValue::Number)
        }

        fn literal(&mut self, literal: &str) -> Result<(), String> {
            if self.text[self.at..].starts_with(literal) {
                self.at += literal.len();
                Ok(())
            } else {
                Err(format!("expected {literal} at byte {}", self.at))
            }
        }
    }

    fn sample_capabilities() -> Capabilities {
        Capabilities {
            larp_version: "0.1.0",
            os: OsInfo {
                name: "Windows 11 Pro".to_owned(),
                display_version: Some("24H2".to_owned()),
                build: Some("26100".to_owned()),
                ubr: Some(2314),
                arch: "x86_64",
            },
            adapter: Some(AdapterInfo {
                description: "NVIDIA GeForce RTX 4070 Ti SUPER".to_owned(),
                vendor_id: 0x10de,
                device_id: 0x2705,
                subsystem_id: 0x0000_0000,
                revision: 0,
                luid_high: 0,
                luid_low: 0x1234,
                dedicated_video_memory: 24 << 30,
                dedicated_system_memory: 0,
                shared_system_memory: 16 << 30,
                driver_version: Some("32.0.15.6094".to_owned()),
                driver_date: Some("2024-11-15".to_owned()),
                bar1_bytes: Some(24 << 30),
            }),
            adapters: vec![AdapterSummary {
                description: "NVIDIA GeForce RTX 4070 Ti SUPER".to_owned(),
                vendor_id: 0x10de,
                device_id: 0x2705,
            }],
            features: Some(Features {
                feature_level: "12_2".to_owned(),
                shader_model: Some(103),
                tiled_resources_tier: Some(4),
                raytracing_tier: Some(11),
                mesh_shader_tier: Some(10),
                enhanced_barriers: Some(true),
                relaxed_format_casting: Some(true),
                gpu_upload_heap: Some(true),
                wave_lane_min: Some(32),
                wave_lane_max: Some(32),
            }),
            agility: Some(AgilityRuntime {
                requested_sdk_version: 620,
                system_sdk_version: 620,
                source: r"the version of D3D12\D3D12Core.dll beside larp.exe".to_owned(),
            }),
            agility_core_version: Some([1, 620, 2, 0]),
            libraries: vec![LibraryInfo {
                library: "DLSS super resolution",
                file: "nvngx_dlss.dll",
                status: LibraryStatus::Found,
                location: Some(r"dlss\".to_owned()),
                version: Some([310, 2, 1, 0]),
            }],
            diagnostics: vec![Diagnostic {
                level: "warn",
                text: "raytracing tier is 1.0; larp's ray tracing needs DXR 1.1".to_owned(),
            }],
            failures: Vec::new(),
            partial: false,
        }
    }

    /// A hybrid, non-NVIDIA machine: an AMD discrete GPU the device was made
    /// on and library files in every state a public report can show.
    /// Synthesised: no such hardware is required.
    fn non_nvidia_fixture() -> Capabilities {
        Capabilities {
            larp_version: "0.1.0",
            os: OsInfo {
                name: "Windows 10 Pro".to_owned(),
                display_version: Some("22H2".to_owned()),
                build: Some("19045".to_owned()),
                ubr: Some(5487),
                arch: "x86_64",
            },
            adapter: Some(AdapterInfo {
                description: "AMD Radeon RX 7900 XTX".to_owned(),
                vendor_id: 0x1002,
                device_id: 0x744c,
                subsystem_id: 0x0e3a_1da2,
                revision: 0xc8,
                luid_high: 1,
                luid_low: 0x0000_abcd,
                dedicated_video_memory: 24 << 30,
                dedicated_system_memory: 0,
                shared_system_memory: 16 << 30,
                driver_version: Some("32.0.21001.1005".to_owned()),
                driver_date: Some("2026-05-12".to_owned()),
                bar1_bytes: None,
            }),
            adapters: vec![AdapterSummary {
                description: "AMD Radeon RX 7900 XTX".to_owned(),
                vendor_id: 0x1002,
                device_id: 0x744c,
            }],
            features: Some(Features {
                wave_lane_max: Some(64),
                ..sample_capabilities().features.unwrap()
            }),
            agility: Some(AgilityRuntime {
                requested_sdk_version: 616,
                system_sdk_version: 616,
                source: "no D3D12\\D3D12Core.dll beside larp.exe".to_owned(),
            }),
            agility_core_version: None,
            libraries: vec![
                LibraryInfo {
                    library: "FSR loader",
                    file: "amd_fidelityfx_loader_dx12.dll",
                    status: LibraryStatus::Found,
                    location: Some(r"fsr\".to_owned()),
                    version: Some([2, 2, 1, 0]),
                },
                LibraryInfo {
                    library: "FSR upscaler",
                    file: "amd_fidelityfx_upscaler_dx12.dll",
                    status: LibraryStatus::Found,
                    location: Some(r"fsr\".to_owned()),
                    version: None,
                },
                LibraryInfo {
                    library: "DLSS super resolution",
                    file: "nvngx_dlss.dll",
                    status: LibraryStatus::Unreadable,
                    location: Some("beside larp.exe".to_owned()),
                    version: None,
                },
                LibraryInfo {
                    library: "Streamline interposer",
                    file: "sl.interposer.dll",
                    status: LibraryStatus::Missing,
                    location: None,
                    version: None,
                },
            ],
            diagnostics: Vec::new(),
            failures: Vec::new(),
            partial: false,
        }
    }

    fn fixture_os() -> OsInfo {
        OsInfo {
            name: "Windows 10 Pro".to_owned(),
            display_version: Some("22H2".to_owned()),
            build: Some("19045".to_owned()),
            ubr: Some(5487),
            arch: "x86_64",
        }
    }

    fn fixture_libraries() -> Vec<LibraryInfo> {
        vec![
            LibraryInfo {
                library: "FSR loader",
                file: "amd_fidelityfx_loader_dx12.dll",
                status: LibraryStatus::Found,
                location: Some(r"fsr\".to_owned()),
                version: Some([2, 2, 1, 0]),
            },
            LibraryInfo {
                library: "DLSS frame generation",
                file: "nvngx_dlssg.dll",
                status: LibraryStatus::Unreadable,
                location: Some("beside larp.exe".to_owned()),
                version: None,
            },
            LibraryInfo {
                library: "Streamline PCL",
                file: "sl.pcl.dll",
                status: LibraryStatus::Missing,
                location: None,
                version: None,
            },
        ]
    }

    fn assembled(probe: Probe) -> Capabilities {
        Capabilities::assemble(probe, None, fixture_os(), None, fixture_libraries())
    }

    /// A machine with no usable D3D12 device: the enumerated hardware is
    /// still listed, the stage and reason are recorded, and the libraries
    /// are still inspected.
    fn device_failure_fixture() -> Capabilities {
        assembled(Probe {
            adapters: vec![AdapterSummary {
                description: "AMD Radeon RX 580".to_owned(),
                vendor_id: 0x1002,
                device_id: 0x67df,
            }],
            adapter: None,
            features: None,
            failures: vec![ReportFailure {
                stage: "device creation".to_owned(),
                reason: "adapter #1 (AMD Radeon RX 580) does not make a D3D12 device".to_owned(),
            }],
        })
    }

    /// A machine whose D3D12 runtime is missing: enumeration may still name
    /// hardware, but no device can be made.
    fn missing_runtime_fixture() -> Capabilities {
        assembled(Probe {
            adapters: vec![AdapterSummary {
                description: "NVIDIA GeForce RTX 3060".to_owned(),
                vendor_id: 0x10de,
                device_id: 0x2504,
            }],
            adapter: None,
            features: None,
            failures: vec![ReportFailure {
                stage: "device creation".to_owned(),
                reason:
                    "D3D12CreateDevice failed: 0x8007007E (The specified module could not be found)"
                        .to_owned(),
            }],
        })
    }

    /// DXGI enumerates no hardware adapter at all.
    fn no_hardware_fixture() -> Capabilities {
        assembled(Probe {
            adapters: Vec::new(),
            adapter: None,
            features: None,
            failures: vec![
                ReportFailure {
                    stage: "adapter enumeration".to_owned(),
                    reason: "DXGI reports no hardware adapter".to_owned(),
                },
                ReportFailure {
                    stage: "device creation".to_owned(),
                    reason: "D3D12CreateDevice returned no device".to_owned(),
                },
            ],
        })
    }

    /// A device made, but a feature query failed: the values that were read
    /// are still reported, and the report is partial.
    fn feature_failure_fixture() -> Capabilities {
        assembled(Probe {
            adapters: vec![AdapterSummary {
                description: "AMD Radeon RX 7900 XTX".to_owned(),
                vendor_id: 0x1002,
                device_id: 0x744c,
            }],
            adapter: Some(AdapterInfo {
                description: "AMD Radeon RX 7900 XTX".to_owned(),
                vendor_id: 0x1002,
                device_id: 0x744c,
                ..Default::default()
            }),
            features: Some(Features {
                feature_level: "unknown".to_owned(),
                // What `Features::query` returns when OPTIONS5 fails.
                raytracing_tier: None,
                ..sample_capabilities().features.unwrap()
            }),
            failures: vec![ReportFailure {
                stage: "feature query D3D12_OPTIONS5".to_owned(),
                reason: "E_FAIL".to_owned(),
            }],
        })
    }

    /// A description from an `AdapterDesc` that exercises JSON escaping and
    /// redaction: quotes, backslashes, a newline, non-ASCII, and a profile
    /// path.
    fn wild_description_fixture() -> Capabilities {
        let description = "Radeon \"RX\" \\ 7900 XTX\nC:\\Users\\alice\\GPU — café".to_owned();
        assembled(Probe {
            adapters: vec![AdapterSummary {
                description: description.clone(),
                vendor_id: 0x1002,
                device_id: 0x744c,
            }],
            adapter: Some(AdapterInfo {
                description,
                vendor_id: 0x1002,
                device_id: 0x744c,
                ..Default::default()
            }),
            features: Some(sample_capabilities().features.unwrap()),
            failures: Vec::new(),
        })
    }

    #[test]
    fn driver_version_components_are_the_four_high_halves() {
        let packed = (32u64 << 48) | (0u64 << 32) | (15u64 << 16) | 6094;
        assert_eq!(
            driver_version_text(packed as i64).as_deref(),
            Some("32.0.15.6094")
        );
        assert_eq!(driver_version_text(0), None);
        assert_eq!(driver_version_text(-1), None);
    }

    #[test]
    fn filetime_dates_are_civil_dates() {
        assert_eq!(
            filetime_date(116_444_736_000_000_000).as_deref(),
            Some("1970-01-01")
        );
        assert_eq!(
            filetime_date(125_911_584_000_000_000).as_deref(),
            Some("2000-01-01")
        );
        assert_eq!(
            filetime_date(133_485_408_000_000_000).as_deref(),
            Some("2024-01-01")
        );
        assert_eq!(filetime_date(0), None);
    }

    #[test]
    fn tiers_and_shader_models_read_as_d3d12_writes_them() {
        assert_eq!(tier_text(0), "not supported");
        assert_eq!(tier_text(10), "1.0");
        assert_eq!(tier_text(11), "1.1");
        assert_eq!(tier_text(20), "2.0");
        assert_eq!(plain_tier_text(0), "not supported");
        assert_eq!(plain_tier_text(4), "4");
        assert_eq!(feature_level_text(0xc200), "12_2");
        assert_eq!(feature_level_text(0xc100), "12_1");
        let features = sample_capabilities().features.unwrap();
        assert_eq!(features.shader_model_text(), "6.7");
        assert_eq!(size_text(24 << 30), "24576 MiB (24.0 GiB)");
    }

    #[test]
    fn users_in_paths_are_redacted() {
        for text in [
            r"C:\Users\alice\Larp\bin\larp.exe",
            "C:/Users/alice/Larp/bin/larp.exe",
            "/home/alice/larp/bin/larp.exe",
            r"\\?\C:\Users\alice\Larp",
            r"\\server\share\Users\alice\Larp",
        ] {
            let redacted = redact(text);
            assert!(!redacted.contains("alice"), "{text} -> {redacted}");
            assert!(redacted.contains("<profile>"), "{text} -> {redacted}");
            assert!(!redacted.contains("C:"), "drive root leaked: {redacted}");
            assert!(
                !redacted.contains("server"),
                "UNC server leaked: {redacted}"
            );
            assert!(!redacted.contains("share"), "UNC share leaked: {redacted}");
            assert!(
                !redacted.contains("\\\\?\\"),
                "extended path root leaked: {redacted}"
            );
            assert!(!redacted.contains("/home/"), "home root leaked: {redacted}");
        }
        assert_eq!(redact("no user here"), "no user here");
    }

    /// Regression coverage: a Windows account whose name
    /// contains a space ("Default Account", "John Doe") used to leak its second
    /// word into the report because scanning stopped at the first space after
    /// the marker. Space is no longer a segment terminator; masking stops only at
    /// path separators or quotes.
    #[test]
    fn profile_names_with_spaces_are_fully_masked() {
        for text in [
            r"C:\Users\alex smith\Desktop\logs.txt",
            r"D:\Users\John Doe\game-data.zip",
            "/home/bob builder/game-data.zip",
        ] {
            let redacted = redact(text);
            assert!(!redacted.contains("alex"), "{text} -> {redacted}");
            assert!(!redacted.contains("smith"), "{text} -> {redacted}");
            assert!(redacted.contains("<profile>"), "{text} -> {redacted}");
            assert!(!redacted.contains("C:"), "drive root leaked: {redacted}");
            assert!(
                !redacted.contains("server"),
                "UNC server leaked: {redacted}"
            );
            assert!(!redacted.contains("share"), "UNC share leaked: {redacted}");
            assert!(
                !redacted.contains("\\\\?\\"),
                "extended path root leaked: {redacted}"
            );
            assert!(!redacted.contains("/home/"), "home root leaked: {redacted}");
        }
        // A hyphen inside a segment is not a terminator either.
        let hyphenated = redact(r"C:\Users\Test-user\logs.txt");
        assert!(!hyphenated.contains("Test"), "{hyphenated}");
        assert!(hyphenated.contains("<profile>"), "{hyphenated}");
    }

    #[test]
    fn the_markdown_report_has_the_sections_and_no_absolute_paths() {
        let markdown = sample_capabilities().to_markdown();
        for heading in [
            "# larp GPU report",
            "## Adapter",
            "## D3D12 features",
            "## Agility SDK",
            "## Upscaler and frame-generation libraries",
            "## Diagnostics",
        ] {
            assert!(markdown.contains(heading), "missing {heading}");
        }
        assert!(markdown.contains("NVIDIA GeForce RTX 4070 Ti SUPER"));
        assert!(markdown.contains("| Raytracing tier (DXR) | 1.1 |"));
        assert!(markdown.contains("| Highest shader model | 6.7 |"));
        assert!(markdown.contains("**WARN**"));
        assert!(!markdown.contains("C:\\"));
    }

    #[test]
    fn the_json_report_is_one_object_with_stable_fields() {
        let json = sample_capabilities().to_json();
        assert!(json.starts_with('{'));
        assert!(json.trim_end().ends_with('}'));
        for field in [
            "\"schema\": 1",
            "\"generator\": \"larp gpu-report\"",
            "\"note\": \"diagnostic report only",
            "\"adapter\"",
            "\"features\"",
            "\"agility\"",
            "\"libraries\"",
            "\"diagnostics\"",
            "\"failures\": []",
            "\"adapters\"",
            "\"partial\": false",
            "\"status\": \"found\"",
        ] {
            assert!(json.contains(field), "missing {field}\n{json}");
        }
        // The object is valid enough to be read back: balanced braces and no
        // raw newline inside a string (every newline is an escape).
        assert_eq!(json.matches('{').count(), json.matches('}').count());
        assert_eq!(json.matches('[').count(), json.matches(']').count());
        assert!(json.contains("\"raytracing_tier\": 11"));
        assert!(json.contains("\"version\": \"310.2.1.0\""));
    }

    #[test]
    fn device_failure_fixture_renders_fail_and_library_states() {
        let capabilities = device_failure_fixture();
        assert!(capabilities.partial);
        let markdown = capabilities.to_markdown();
        assert!(markdown.contains("## Failures"), "{markdown}");
        assert!(
            markdown.contains("**FAIL** (`device creation`): adapter #1 (AMD Radeon RX 580) does not make a D3D12 device"),
            "{markdown}"
        );
        assert!(
            markdown.contains("AMD Radeon RX 580 (0x1002:0x67df)"),
            "{markdown}"
        );
        assert!(markdown.contains("| DLSS frame generation | nvngx_dlssg.dll | unreadable | beside larp.exe | not inspected |"), "{markdown}");
        assert!(
            markdown.contains("present in beside larp.exe but could not be read"),
            "{markdown}"
        );
        assert!(
            markdown.contains(
                "| FSR loader | amd_fidelityfx_loader_dx12.dll | found | fsr\\ | 2.2.1.0 |"
            ),
            "{markdown}"
        );
        assert!(
            markdown.contains("| Streamline PCL | sl.pcl.dll | missing | - | - |"),
            "{markdown}"
        );
        assert!(
            markdown.contains("(no adapter was selected; no D3D12 device was made)"),
            "{markdown}"
        );
        assert!(markdown.contains("(no device was queried)"), "{markdown}");
        let json = capabilities.to_json();
        assert!(parse_json(&json).is_ok(), "{json}");
        assert!(json.contains("\"adapter\": null"));
        assert!(json.contains("\"features\": null"));
        assert!(json.contains("\"partial\": true"));
        assert!(json.contains("\"stage\": \"device creation\""));
        assert!(json.contains("\"reason\": \"adapter #1 (AMD Radeon RX 580)"));
        assert!(json.contains("\"description\": \"AMD Radeon RX 580\""));
        assert!(json.contains("\"status\": \"unreadable\""));
        assert!(json.contains("\"status\": \"missing\""));
        assert!(json.contains("\"status\": \"found\""));
    }

    #[test]
    fn missing_runtime_and_no_hardware_fixtures_still_emit_json() {
        for capabilities in [missing_runtime_fixture(), no_hardware_fixture()] {
            let markdown = capabilities.to_markdown();
            let json = capabilities.to_json();
            assert!(capabilities.partial);
            assert!(parse_json(&json).is_ok(), "{json}");
            assert!(json.contains("\"partial\": true"));
            assert!(json.contains("\"adapter\": null"));
            assert!(markdown.contains("partial report"), "{markdown}");
            assert!(markdown.contains("## Failures"), "{markdown}");
            assert!(markdown.contains("**FAIL**"), "{markdown}");
            assert!(!markdown.contains("C:\\"), "{markdown}");
        }
        let no_hardware = no_hardware_fixture().to_json();
        assert!(no_hardware.contains("\"adapters\": []"), "{no_hardware}");
        assert!(
            no_hardware.contains("\"stage\": \"adapter enumeration\""),
            "{no_hardware}"
        );
    }

    #[test]
    fn a_feature_query_failure_keeps_the_capabilities_it_read() {
        let capabilities = feature_failure_fixture();
        assert!(capabilities.partial);
        let json = capabilities.to_json();
        assert!(parse_json(&json).is_ok(), "{json}");
        assert!(
            json.contains("\"stage\": \"feature query D3D12_OPTIONS5\""),
            "{json}"
        );
        assert!(json.contains("\"feature_level\": \"unknown\""), "{json}");
        assert!(json.contains("\"raytracing_tier\": null"), "{json}");
        let markdown = capabilities.to_markdown();
        assert!(
            markdown.contains("| Raytracing tier (DXR) | unavailable (query failed) |"),
            "{markdown}"
        );
        assert!(
            markdown.contains("## D3D12 features (partial)"),
            "{markdown}"
        );
        assert!(
            markdown.contains("`feature query D3D12_OPTIONS5`"),
            "{markdown}"
        );
    }

    #[test]
    fn wild_adapter_descriptions_are_redacted_and_json_escaped() {
        let capabilities = wild_description_fixture();
        let json = capabilities.to_json();
        let parsed = parse_json(&json).expect("valid JSON");
        assert!(json.contains("\\\"RX\\\""), "{json}");
        assert!(json.contains("\\\\ 7900"), "{json}");
        assert!(json.contains("\\n<profile>\\\\GPU"), "{json}");
        assert!(json.contains("café"), "{json}");
        assert!(!json.contains("alice"), "{json}");
        let strings = json_strings(&parsed);
        for expected in ["Radeon \"RX\" \\ 7900 XTX", "café", "<profile>"] {
            assert!(
                strings.iter().any(|text| text.contains(expected)),
                "missing {expected:?}"
            );
        }
        assert!(strings.iter().all(|text| !text.contains("alice")));
        let markdown = capabilities.to_markdown();
        assert!(markdown.contains("<profile>"), "{markdown}");
        assert!(!markdown.contains("alice"), "{markdown}");
        // A newline from the description must not break the Markdown table.
        assert!(
            !markdown.contains("Radeon \"RX\" \\ 7900 XTX\nC:"),
            "{markdown}"
        );
    }

    #[test]
    fn unreadable_optional_library_is_detected_not_called_missing() {
        let dir =
            std::env::temp_dir().join(format!("larp-gpu-report-unreadable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("nvngx_dlss.dll")).unwrap();
        let libraries = libraries_beside(Some(&dir));
        let dlss = libraries
            .iter()
            .find(|library| library.file == "nvngx_dlss.dll")
            .unwrap();
        assert_eq!(dlss.status, LibraryStatus::Unreadable);
        assert_eq!(dlss.location.as_deref(), Some("beside larp.exe"));
        let missing = libraries
            .iter()
            .find(|library| library.file == "nvngx_dlssg.dll")
            .unwrap();
        assert_eq!(missing.status, LibraryStatus::Missing);
        assert_eq!(missing.location, None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn non_nvidia_fixture_is_sharing_safe() {
        let mut capabilities = non_nvidia_fixture();
        capabilities.diagnostics = diagnostics(
            capabilities.adapter.as_ref(),
            capabilities.features.as_ref(),
            capabilities.agility.as_ref(),
            &capabilities.libraries,
        );
        let markdown = capabilities.to_markdown();
        let json = capabilities.to_json();
        assert!(markdown.contains("AMD Radeon RX 7900 XTX"), "{markdown}");
        assert!(markdown.contains("Vendor ID | 0x1002"), "{markdown}");
        assert!(
            markdown.contains(
                "| FSR loader | amd_fidelityfx_loader_dx12.dll | found | fsr\\ | 2.2.1.0 |"
            ),
            "{markdown}"
        );
        assert!(markdown.contains("| FSR upscaler | amd_fidelityfx_upscaler_dx12.dll | found | fsr\\ | no version resource |"), "{markdown}");
        assert!(markdown.contains("| DLSS super resolution | nvngx_dlss.dll | unreadable | beside larp.exe | not inspected |"), "{markdown}");
        assert!(
            markdown.contains("| Streamline interposer | sl.interposer.dll | missing | - | - |"),
            "{markdown}"
        );
        assert!(markdown.contains("**WARN**"), "{markdown}");
        assert!(json.contains("\"status\": \"unreadable\""));
        for output in [&markdown, &json] {
            let lower = output.to_ascii_lowercase();
            assert!(!output.contains("C:\\"), "absolute path leaked: {output}");
            assert!(!lower.contains("users\\"), "profile path leaked: {output}");
            assert!(
                !lower.contains("hostname"),
                "hostname field leaked: {output}"
            );
            assert!(!lower.contains("serial"), "serial field leaked: {output}");
            assert!(
                !lower.contains("machine_guid"),
                "machine GUID field leaked: {output}"
            );
        }
    }

    #[test]
    fn the_machine_name_and_domain_are_redacted_when_present() {
        for variable in ["COMPUTERNAME", "USERDOMAIN"] {
            let Ok(value) = std::env::var(variable) else {
                continue;
            };
            let value = value.trim();
            if value.len() < 3 {
                continue;
            }
            let redacted = redact(&format!("seen on {value}"));
            assert!(!redacted.contains(value), "{variable} leaked: {redacted}");
            assert!(
                redacted.contains("<host>") || redacted.contains("<domain>"),
                "{variable} -> {redacted}"
            );
        }
    }

    #[test]
    fn machine_identifiers_are_redacted_case_insensitively_even_when_short() {
        TEST_REDACTION_VALUES.with(|values| {
            *values.borrow_mut() =
                Some(["G7".to_owned(), "DomainX".to_owned(), "UserX".to_owned()]);
        });

        let redacted = redact(
            "host=g7 domain=DOMAINX user=userx; embedded=xUserXx; paths=C:\\Users\\UserX\\GPU",
        );

        TEST_REDACTION_VALUES.with(|values| *values.borrow_mut() = None);
        assert_eq!(
            redacted,
            "host=<host> domain=<domain> user=<user>; embedded=xUserXx; paths=<profile>\\GPU"
        );
    }

    #[test]
    fn the_report_adapter_is_named_by_the_device_luid() {
        // A LUID no adapter should have: the description still carries it,
        // so a report always names which LUID the device came from.
        let luid = LUID {
            LowPart: 0xffff_fffe,
            HighPart: 0x7fff_ffff,
        };
        let (desc, _) = adapter_for_luid(luid);
        assert_eq!(desc.AdapterLuid.HighPart, luid.HighPart);
        assert_eq!(desc.AdapterLuid.LowPart, luid.LowPart);

        // And on a machine with a D3D12 device, the live selection is by the
        // device's own LUID. Skipped where no device can be made.
        let Ok((device, desc, _)) = open_device() else {
            return;
        };
        let luid = unsafe { device.GetAdapterLuid() };
        assert_eq!(desc.AdapterLuid.HighPart, luid.HighPart);
        assert_eq!(desc.AdapterLuid.LowPart, luid.LowPart);
    }

    #[test]
    fn the_report_keeps_only_features_a_triage_decision_uses() {
        let json = sample_capabilities().to_json();
        for removed in [
            "resource_binding_tier",
            "resource_heap_tier",
            "sampler_feedback_tier",
            "wave_mma_tier",
            "variable_shading_rate_tier",
            "view_instancing_tier",
            "programmable_sample_positions_tier",
            "cross_node_sharing_tier",
            "work_graphs_tier",
            "barycentrics",
            "int64_shader_ops",
            "native_16_bit_shader_ops",
            "uma",
            "tile_based_renderer",
            "max_gpu_va_bits_per_resource",
            "max_gpu_va_bits_per_process",
        ] {
            assert!(
                !json.contains(removed),
                "{removed} should not be in the report"
            );
        }
    }

    #[test]
    fn missing_capabilities_warn_but_12_0_is_not_itself_warned_about() {
        let features = Features {
            feature_level: "12_0".to_owned(),
            shader_model: Some(101),
            raytracing_tier: Some(10),
            enhanced_barriers: Some(false),
            ..Default::default()
        };
        let diagnostics = diagnostics(None, Some(&features), None, &[]);
        let texts: Vec<&str> = diagnostics.iter().map(|d| d.text.as_str()).collect();
        assert!(
            !texts
                .iter()
                .any(|text| text.contains("12_1") || text.contains("feature level")),
            "{texts:?}"
        );
        assert!(
            texts
                .iter()
                .any(|text| text.contains("raytracing tier is 1.0")),
            "{texts:?}"
        );
        assert!(texts.iter().any(|text| text.contains("6.5")), "{texts:?}");
        assert!(
            texts.iter().any(|text| text.contains("enhanced barriers")),
            "{texts:?}"
        );
        assert!(
            texts.iter().any(|text| text.contains("0 of 0")),
            "{texts:?}"
        );
        assert!(diagnostics.iter().all(|d| d.level != "fail"));
    }

    #[test]
    fn a_failed_feature_query_is_unavailable_not_a_missing_capability() {
        let failed = Features {
            raytracing_tier: None,
            ..sample_capabilities().features.unwrap()
        };
        let zero = Features {
            raytracing_tier: Some(0),
            ..sample_capabilities().features.unwrap()
        };
        let texts = |f: &Features| {
            diagnostics(None, Some(f), None, &[])
                .into_iter()
                .map(|d| d.text)
                .collect::<Vec<_>>()
        };
        assert!(
            !texts(&failed).iter().any(|t| t.contains("raytracing tier")),
            "{:?}",
            texts(&failed)
        );
        assert!(
            texts(&zero)
                .iter()
                .any(|t| t.contains("raytracing tier is not supported")),
            "{:?}",
            texts(&zero)
        );
        let render = |f: Features| {
            let mut capabilities = sample_capabilities();
            capabilities.features = Some(f);
            (capabilities.to_markdown(), capabilities.to_json())
        };
        let (markdown, json) = render(failed);
        assert!(markdown.contains("| Raytracing tier (DXR) | unavailable (query failed) |"));
        assert!(json.contains("\"raytracing_tier\": null"), "{json}");
        let (markdown, json) = render(zero);
        assert!(markdown.contains("| Raytracing tier (DXR) | not supported |"));
        assert!(json.contains("\"raytracing_tier\": 0"), "{json}");
    }

    #[test]
    fn shader_model_steps_down_through_every_6_x_model() {
        let fail = || windows::core::Error::from_hresult(windows::Win32::Foundation::E_INVALIDARG);
        let mut asked = Vec::new();
        let mut failures = Vec::new();
        let model = shader_model_with(
            |requested| {
                asked.push(requested.0);
                if requested.0 > D3D_SHADER_MODEL_6_7.0 {
                    Err(fail())
                } else {
                    Ok(requested.0 as u32)
                }
            },
            &mut failures,
        );
        assert_eq!(model, Some(0x67));
        assert!(failures.is_empty(), "a model was found: no failure");
        assert_eq!(asked, vec![0x69, 0x68, 0x67]);

        let mut asked = Vec::new();
        let model = shader_model_with(
            |requested| {
                asked.push(requested.0);
                Err(fail())
            },
            &mut failures,
        );
        assert_eq!(model, None);
        assert_eq!(asked, (0x60..=0x69).rev().collect::<Vec<_>>());
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].stage, "feature query SHADER_MODEL");
    }

    #[test]
    fn redaction_never_panics_and_scrubs_every_profile_in_one_message() {
        for (text, gone) in [
            (
                r"\\srv\share\Users\alice\a.dll, /home/bob/x",
                &["alice", "bob", "srv", "share"][..],
            ),
            (r"\\?\C:\Users\alice and \Users\bob", &["alice", "bob"][..]),
            ("パスC:\\Users\\alice\\a.log", &["alice", "C:"][..]),
            ("ééC:\\Users\\alice", &["alice"][..]),
            ("/home/C:\\Users\\alice\\x", &["alice"][..]),
            (r"Z:\home\carol\.wine\drive_c", &["carol", "Z:"][..]),
        ] {
            let redacted = redact(text);
            for leaked in gone {
                assert!(!redacted.contains(leaked), "{text} -> {redacted}");
            }
            assert!(redacted.contains("<profile>"), "{text} -> {redacted}");
        }
        // An earlier, unrelated `\\` keeps the text between it and the path.
        assert_eq!(
            redact(r"\\.\pipe\larp then C:\Users\alice\x"),
            r"\\.\pipe\larp then <profile>\x"
        );
    }

    #[test]
    fn identifiers_before_a_period_or_domain_are_redacted_in_both_formats() {
        TEST_REDACTION_VALUES.with(|values| {
            *values.borrow_mut() = Some([
                "DESKTOP-X".to_owned(),
                "CORPX".to_owned(),
                "john.doe".to_owned(),
            ]);
        });
        let mut capabilities = wild_description_fixture();
        let description = "seen on desktop-x. host desktop-x.corp.example.com user John.Doe. \
                           keep xdesktop-xx";
        if let Some(adapter) = capabilities.adapter.as_mut() {
            adapter.description = description.to_owned();
        }
        let markdown = capabilities.to_markdown();
        let json = capabilities.to_json();
        TEST_REDACTION_VALUES.with(|values| *values.borrow_mut() = None);
        for output in [&markdown, &json] {
            let lower = output.to_ascii_lowercase();
            assert!(output.contains("seen on <host>."), "{output}");
            assert!(output.contains("host <host>.corp.example.com"), "{output}");
            assert!(output.contains("user <user>."), "{output}");
            assert!(!lower.contains("john.doe"), "{output}");
            assert!(output.contains("xdesktop-xx"), "{output}");
        }
    }
}
