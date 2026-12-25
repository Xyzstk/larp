//! A stabiliser of DLSS super resolution's picture, recorded in the title's
//! list right behind the evaluation and ahead of the sharpening
//! (`crate::sharpen`).
//!
//! The title renders its ray-traced reflections and shadows at half size
//! and leaves their last denoising to its own TAA2, which averages the
//! leftover pattern away. DLSS super resolution is no denoiser: it keeps
//! that pattern, a stipple of period 2 on glossy surfaces, as detail. Two
//! parts take it out again, each switched by the settings ([`Mode`]):
//!
//! - the notch: where the render size is the output size (native, DLAA),
//!   the parts of luma that alternate every pixel along x, y or the
//!   diagonal, measured in a 7x7 binomial window, are taken out where they
//!   are most of the window's variance ([`NOTCH_LOW`], [`NOTCH_HIGH`]). A
//!   one-pixel line, a dot or wood grain falls below that; a checker,
//!   stripes or a one-in-four pattern does not. (Below native the stipple
//!   is not at the output's period-2, and the notch is left out.)
//! - the temporal part: a history of the output, reprojected by the title's
//!   motion vectors and clipped to the neighbourhood's box, is blended in
//!   where the notch acted or where the pixel flickers against its last
//!   frames more than its neighbours differ ([`LEAST_ALPHA`]); motion and
//!   a disocclusion (the neighbours' vectors parting) take the history out.
//!
//! Both work in a tone-mapped (`c / (1 + max(c))`, exactly invertible)
//! YCoCg space, so the linear HDR picture (the context's FFX_HDR) and the
//! SDR one go through the same arithmetic. A pixel neither part changed
//! keeps DLSS's value bit for bit: the shader does not write it.
//!
//! # Motion vectors
//!
//! The title's vectors go to NGX as they are, with the dispatch's scale
//! (`crate::dlss` `evaluate`, `MV.Scale`), its low-resolution flag unless
//! the context says display-resolution vectors, and no jitter flag unless
//! the context sets FFX_MV_JITTERED. They are in pixels of their grid
//! after the scale and point from this frame to the last: the layer's own
//! frame generation reads them so (`crate::mvfg`, `mvfg.hlsl`: "A(p + m(p))
//! = B(p)", A the older frame), and Streamline is handed the same scale
//! over the grid (`crate::dlssfg` `constants`, `mvec_scale`). So a pixel's
//! last-frame UV is its UV plus the vector times scale over grid
//! ([`motion_mapping`]). Jittered vectors would put each frame's jitter
//! into the reprojection: the temporal part is left out for them.
//!
//! # The pass ([`record`])
//!
//! The output stands in the unordered access layout (`crate::dlss`
//! `output`). Its first subresource is copied into a texture of ours, which
//! rests in the common layout (taken to the copy's layout and back around
//! the copy), and the shader reads that copy, the history of the last
//! frame and the motion vectors, and writes the output and the other
//! history. The two histories (RGBA16F at the output size, the flicker
//! estimate in alpha) rest in the common layout, which holds the read; the
//! one written is taken to the unordered access layout and back around the
//! dispatch. In lazy mode, a spatial-only pass writes one history
//! without reading it. The second surface is made before the first
//! temporal pass so its previous frame remains available. Global barriers
//! around it order the motion vectors' read
//! (`crate::barriers::global_compute_read`). Its views go into a slot of a
//! ring ([`crate::ring`]), which the list holds with the textures until it
//! is reset; the title's next draw or dispatch sets its own state again
//! (`crate::draw::State::after_foreign`).
//!
//! The history restarts ([`history_follows`]) at its first use, when its
//! textures are made again, after a frame without a pass of this (a frame
//! skipped, a second dispatch in a frame, a frame of ray reconstruction's:
//! [`skipped`]), for another output, and at a reset of the title's or
//! DLSS's.
//!
//! A failure (the compiler, the host's objects, an output the shader
//! cannot read and write) is said once and gives the pass up for the run:
//! the picture stays as DLSS made it.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::barriers::{ACCESS_COPY_DEST, ACCESS_COPY_SOURCE, ACCESS_UNORDERED_ACCESS, LAYOUT_COMMON, LAYOUT_UNORDERED_ACCESS};
use crate::host::HostList;
use crate::ring::RingState;

/// What the stabiliser does, as the settings ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    /// Nothing: DLSS's picture as it made it.
    Off = 0,
    /// The notch alone.
    Notch = 1,
    /// The temporal part alone.
    Temporal = 2,
    /// Both (the default).
    On = 3,
    /// Both, with looser thresholds, and on moving pixels too: acts on far
    /// more of the picture.
    Strong = 4,
}

impl Mode {
    /// The mode where the settings name none.
    pub const DEFAULT: Mode = Mode::On;

    /// The mode of a setting's value (the number of its choice: 0 off,
    /// 1 notch, 2 temporal, 3 on, 4 strong); `None` (unset) and any other
    /// number: [`Mode::DEFAULT`].
    pub fn of_value(value: Option<f64>) -> Mode {
        match value {
            Some(0.0) => Mode::Off,
            Some(1.0) => Mode::Notch,
            Some(2.0) => Mode::Temporal,
            Some(3.0) => Mode::On,
            Some(4.0) => Mode::Strong,
            _ => Mode::DEFAULT,
        }
    }

    fn of_bits(bits: u8) -> Mode {
        Mode::of_value(Some(f64::from(bits)))
    }

    fn notch(self) -> bool {
        matches!(self, Mode::Notch | Mode::On | Mode::Strong)
    }

    fn temporal(self) -> bool {
        matches!(self, Mode::Temporal | Mode::On | Mode::Strong)
    }

    /// The looser thresholds ([`Mode::Strong`]).
    fn strong(self) -> bool {
        self == Mode::Strong
    }

    /// Its name, as the settings write it.
    pub fn name(self) -> &'static str {
        match self {
            Mode::Off => "off",
            Mode::Notch => "notch",
            Mode::Temporal => "temporal",
            Mode::On => "on",
            Mode::Strong => "strong",
        }
    }
}

/// The mode asked for; [`Mode::DEFAULT`] until the settings ask ([`ask`]).
static ASKED: AtomicU8 = AtomicU8::new(Mode::DEFAULT as u8);

/// Asks for `mode`, taken at the next dispatch. Off also lets the
/// textures go (the lists still running keep theirs).
pub fn ask(mode: Mode) {
    ASKED.store(mode as u8, Relaxed);
    if mode == Mode::Off {
        let mut history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        history.textures = None;
        history.last = None;
    }
}

/// The mode asked for.
pub fn mode() -> Mode {
    Mode::of_bits(ASKED.load(Relaxed))
}

/// The coherence (period-2 energy over the window's variance) below which
/// the notch takes nothing out, and from which it takes the whole: a
/// one-pixel line comes to 0.45 at its centre, a dot to 0.33, white noise
/// to about 0.16, a pure checker or stripes to 1.
pub(crate) const NOTCH_LOW: f32 = 0.45;
pub(crate) const NOTCH_HIGH: f32 = 0.75;
/// [`Mode::Strong`]'s: from a little above white noise's coherence.
pub(crate) const STRONG_NOTCH_LOW: f32 = 0.2;
pub(crate) const STRONG_NOTCH_HIGH: f32 = 0.4;
/// Added to the window's variance (tone-mapped luma squared), so a pattern
/// of a few thousandths in a flat area is left alone.
pub(crate) const NOTCH_FLOOR: f32 = 1e-6;
/// The notch's strength where it acts.
const NOTCH_STRENGTH: f32 = 1.0;
/// How fast the flicker estimate follows a still pixel's squared change of
/// luma, and how much of it a moving pixel keeps each frame.
const FLICKER_RATE: f32 = 0.25;
const FLICKER_FADE: f32 = 0.75;
/// Added to the neighbourhood's luma variance the flicker is measured
/// against.
const FLICKER_FLOOR: f32 = 1e-6;
/// Taken off the flicker's ratio to the neighbourhood's variance before the
/// history is weighed in: a pixel must change this much more than its
/// neighbours differ ([`Mode::Strong`]: any change counts).
const FLICKER_BIAS: f32 = 0.5;
const STRONG_FLICKER_BIAS: f32 = 0.0;
/// Motion below this many output pixels a frame counts as still.
const STILL_PIXELS: f32 = 1.0;
/// [`Mode::Strong`]'s: the flicker is followed on pixels moving up to this
/// fast, so reflections stay steady while the camera turns or the car
/// drives (the box the history is clipped to keeps it from ghosting).
const STRONG_STILL_PIXELS: f32 = 64.0;
/// The least weight of the current frame, where the history is trusted
/// most.
const LEAST_ALPHA: f32 = 0.1;
/// Motion of this many output pixels a frame takes the history out.
const MOTION_PIXELS: f32 = 8.0;
/// [`Mode::Strong`]'s.
const STRONG_MOTION_PIXELS: f32 = 32.0;
/// The neighbours' vectors parting by more than this many output pixels
/// start to take the history out; this many more take it out whole.
const SPREAD_START: f32 = 0.5;
const SPREAD_RANGE: f32 = 1.5;

/// The shader's source: the tuning above as defines, ahead of the file.
fn source() -> String {
    let defines = [
        ("NOTCH_LOW", NOTCH_LOW),
        ("NOTCH_HIGH", NOTCH_HIGH),
        ("STRONG_NOTCH_LOW", STRONG_NOTCH_LOW),
        ("STRONG_NOTCH_HIGH", STRONG_NOTCH_HIGH),
        ("FLICKER_BIAS", FLICKER_BIAS),
        ("STRONG_FLICKER_BIAS", STRONG_FLICKER_BIAS),
        ("NOTCH_FLOOR", NOTCH_FLOOR),
        ("FLICKER_RATE", FLICKER_RATE),
        ("FLICKER_FADE", FLICKER_FADE),
        ("FLICKER_FLOOR", FLICKER_FLOOR),
        ("STILL_PIXELS", STILL_PIXELS),
        ("LEAST_ALPHA", LEAST_ALPHA),
        ("MOTION_PIXELS", MOTION_PIXELS),
        ("STRONG_STILL_PIXELS", STRONG_STILL_PIXELS),
        ("STRONG_MOTION_PIXELS", STRONG_MOTION_PIXELS),
        ("SPREAD_START", SPREAD_START),
        ("SPREAD_RANGE", SPREAD_RANGE),
    ];
    let mut text: String = defines.iter().map(|(name, value)| format!("#define {name} {value:?}\n")).collect();
    text.push_str(SHADER);
    text
}

const SHADER: &str = include_str!("stabilise.hlsl");

/// The shader's group: 16 by 16 pixels (`TILE` in the shader).
const TILE: u32 = 16;

/// Views of a pass: the copy of the output, the history read, the motion
/// vectors (t0-t2), then the output and the history written (u0, u1).
const VIEWS: usize = 5;
const READS: u32 = 3;
/// Slots in the ring: passes whose lists may be in flight at once.
const RING: usize = 8;

/// The format of the two histories.
const HISTORY_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
/// The format of the view written where the motion vectors are none the
/// shader can read (it reads none then).
const NULL_VECTORS: DXGI_FORMAT = DXGI_FORMAT_R16G16_FLOAT;

/// The shader's `flags`: the history holds the last frame at this output.
const HISTORY_VALID: u32 = 1;
/// The shader's `flags`: the output is linear HDR, not clamped to 1.
const HDR: u32 = 2;
/// The shader's `flags`: the looser thresholds ([`Mode::Strong`]).
const STRONG: u32 = 4;

/// The shader's constants (`cbuffer Constants`), in its packing.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Constants {
    size: [u32; 2],
    mv_size: [u32; 2],
    mv_to_uv: [f32; 2],
    notch: f32,
    temporal: f32,
    flags: u32,
}

/// The constants' 32-bit values.
const CONSTANTS: u32 = (size_of::<Constants>() / 4) as u32;
const _: () = assert!(CONSTANTS == 9);
const _: () = assert!(std::mem::offset_of!(Constants, mv_size) == 8);
const _: () = assert!(std::mem::offset_of!(Constants, mv_to_uv) == 16);
const _: () = assert!(std::mem::offset_of!(Constants, notch) == 24);
const _: () = assert!(std::mem::offset_of!(Constants, temporal) == 28);
const _: () = assert!(std::mem::offset_of!(Constants, flags) == 32);

/// The first subresource, as a barrier's range.
const FIRST: [u32; 6] = [0; 6];

/// Why the pass was given up for the run.
static GIVEN_UP: OnceLock<String> = OnceLock::new();
/// A pass was recorded at least once.
static USED: AtomicBool = AtomicBool::new(false);

fn give_up(why: String) {
    if GIVEN_UP.set(why.clone()).is_ok() {
        tracing::warn!("stabiliser: given up for the run; DLSS's picture is not stabilised: {why} (said once)");
    }
}

/// Passes recorded, histories restarted, passes left out for a full ring,
/// since the last report.
#[cfg(feature = "diagnostics")]
mod counts {
    use std::sync::atomic::AtomicU64;
    pub(super) static PASSES: AtomicU64 = AtomicU64::new(0);
    pub(super) static RESTARTS: AtomicU64 = AtomicU64::new(0);
    pub(super) static RING_FULL: AtomicU64 = AtomicU64::new(0);
}

/// What the pass records with: the heap of its views, its slots, the root
/// signature and the pipeline (made at its first pass, None if it could not
/// be).
struct Pass {
    views: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    ring: Mutex<RingState<RING>>,
    root: ID3D12RootSignature,
    pipeline: OnceLock<Option<ID3D12PipelineState>>,
}

// SAFETY: D3D12 objects are free-threaded; the ring is behind its lock.
unsafe impl Send for Pass {}
// SAFETY: as above.
unsafe impl Sync for Pass {}

fn pass(device: &ID3D12Device) -> Option<&'static Pass> {
    static PASS: OnceLock<Option<Pass>> = OnceLock::new();
    PASS.get_or_init(|| Pass::new(device).map_err(|e| give_up(format!("its heap or root signature ({e})"))).ok())
        .as_ref()
}

impl Pass {
    fn new(device: &ID3D12Device) -> windows::core::Result<Pass> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let ranges = [
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
                NumDescriptors: READS,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: 0,
            },
            D3D12_DESCRIPTOR_RANGE {
                RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
                NumDescriptors: VIEWS as u32 - READS,
                BaseShaderRegister: 0,
                RegisterSpace: 0,
                OffsetInDescriptorsFromTableStart: READS,
            },
        ];
        let params = [
            crate::host::root_param_constants(0, CONSTANTS),
            D3D12_ROOT_PARAMETER {
                ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
                Anonymous: D3D12_ROOT_PARAMETER_0 {
                    DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                        NumDescriptorRanges: ranges.len() as u32,
                        pDescriptorRanges: ranges.as_ptr(),
                    },
                },
                ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            },
        ];
        // s0: the history's bilinear reads.
        let sampler = D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            RegisterSpace: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        };
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 1,
            pStaticSamplers: &sampler,
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        // SAFETY: the description points at the live parameters, ranges and
        // sampler; the blob's bytes are used before it is dropped; plain
        // heap creation and queries.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)?;
            let blob = blob.ok_or_else(windows::core::Error::empty)?;
            let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes)?;
            let views: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: kind,
                NumDescriptors: (RING * VIEWS) as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                NodeMask: 0,
            })?;
            Ok(Pass {
                cpu: views.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: views.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                views,
                ring: Mutex::new(RingState::new()),
                root,
                pipeline: OnceLock::new(),
            })
        }
    }

    fn pipeline(&self, device: &ID3D12Device) -> Option<&ID3D12PipelineState> {
        self.pipeline.get_or_init(|| self.make(device).map_err(|e| give_up(format!("its pipeline ({e})"))).ok()).as_ref()
    }

    fn make(&self, device: &ID3D12Device) -> windows::core::Result<ID3D12PipelineState> {
        use windows::core::s;
        let code = crate::host::compile(&source(), s!("main"), s!("cs_5_1"))?;
        // SAFETY: the description points at the live code and root
        // signature through the call.
        unsafe {
            device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&self.root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                ..Default::default()
            })
        }
    }
}

fn lazy_history_value(value: Option<&std::ffi::OsStr>) -> bool {
    larp_core::switch::asked_in("LARP_STABILISE_LAZY_HISTORY", value).unwrap_or(false)
}

fn lazy_history_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| lazy_history_value(std::env::var_os("LARP_STABILISE_LAZY_HISTORY").as_deref()))
}

fn needs_history_pair(lazy: bool, one_queue: bool, temporal: bool) -> bool {
    !lazy || !one_queue || temporal
}

/// One history still seeds the next frame when a spatial-only pass runs.
/// Once both surfaces exist, use the same ping-pong order as before.
fn history_slots(last_written: usize, pair: bool) -> (Option<usize>, usize) {
    if pair { (Some(last_written), 1 - last_written) } else { (None, 0) }
}

/// The one-time creation is private to this texture set, not under HISTORY.
/// A failure gives the pass up as every other texture allocation does.
fn second_history<T>(slot: &OnceLock<Option<T>>, make: impl FnOnce() -> Option<T>) -> Option<&T> {
    slot.get_or_init(make).as_ref()
}

#[cfg(test)]
mod lazy_history_tests {
    use super::{history_slots, lazy_history_value, needs_history_pair, second_history};
    use std::{ffi::OsStr, sync::OnceLock};

    #[test]
    fn only_explicit_on_enables_lazy_history() {
        for value in ["", "0", "no", "false", "garbage", "2"] {
            assert!(!lazy_history_value(Some(OsStr::new(value))));
        }
        assert!(!lazy_history_value(None));
        for value in ["1", "on", "yes", " true "] {
            assert!(lazy_history_value(Some(OsStr::new(value))));
        }
    }

    #[test]
    fn only_explicit_single_queue_spatial_pass_can_use_one_history() {
        for lazy in [false, true] {
            for shared in [false, true] {
                for temporal in [false, true] {
                    assert_eq!(!needs_history_pair(lazy, shared, temporal), lazy && shared && !temporal);
                }
            }
        }
    }

    #[test]
    fn single_surface_seeds_history_and_transitions_without_read_write_aliasing() {
        let mut last = 1; // history from another surface set does not matter here
        let mut surfaces = [None, None];
        let second = OnceLock::new();
        let mut allocations = 1;
        for frame in 0..100 {
            let (read, write) = history_slots(last, false);
            assert_eq!(read, None);
            assert_eq!(write, 0);
            surfaces[write] = Some(frame);
            last = write;
        }
        assert_eq!(allocations, 1);
        assert!(second.get().is_none());
        for frame in 100..200 {
            second_history(&second, || { allocations += 1; Some(()) }).unwrap();
            let (read, write) = history_slots(last, second.get().is_some());
            let read = read.unwrap();
            assert_ne!(read, write);
            assert_eq!(surfaces[read], Some(frame - 1), "previous frame preserved across the first temporal pass");
            surfaces[write] = Some(frame);
            last = write;
        }
        assert_eq!(allocations, 2);
    }

    #[test]
    fn a_failed_second_allocation_is_not_a_ready_pair() {
        let second = OnceLock::<Option<u32>>::new();
        assert_eq!(second_history(&second, || None), None);
        assert_eq!(second_history(&second, || panic!("the pass already gave up")), None);
    }
}

/// The textures of an output of one size and format: the copy of the
/// output and at most two histories, all in the common layout at rest.
struct Textures {
    size: [u32; 2],
    format: DXGI_FORMAT,
    copy: ID3D12Resource,
    first_history: ID3D12Resource,
    second_history: OnceLock<Option<ID3D12Resource>>,
}

// SAFETY: D3D12 objects are free-threaded; the second history is published once.
unsafe impl Send for Textures {}
// SAFETY: as above.
unsafe impl Sync for Textures {}

impl Textures {
    /// New textures for an output of `size` and `format`; None, said, if
    /// the host cannot make them.
    fn make_texture(
        device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT,
        flags: D3D12_RESOURCE_FLAGS, what: &str,
    ) -> Option<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Alignment: 0,
            Width: u64::from(size[0]),
            Height: size[1],
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: flags,
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a texture; the common state is the
        // common layout.
        let result = unsafe {
            device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut made)
        };
        match (result, made) {
            (Ok(()), Some(t)) => {
                crate::hostmem::committed(crate::hostmem::Pool::Stabilise, &heap, &t);
                crate::residency::set_resource(device, &t, crate::residency::Priority::Critical);
                Some(t)
            }
            (result, _) => {
                give_up(format!("{what} ({}x{}, format {}: {result:?})", size[0], size[1], desc.Format.0));
                None
            }
        }
    }

    fn make(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, pair: bool) -> Option<Textures> {
        let copy = Self::make_texture(device, size, format, D3D12_RESOURCE_FLAG_NONE, "a copy of the output")?;
        let first_history = Self::make_texture(device, size, HISTORY_FORMAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, "a history")?;
        let textures = Textures { size, format, copy, first_history, second_history: OnceLock::new() };
        if pair {
            textures.ensure_pair(device)?;
        }
        Some(textures)
    }

    fn ensure_pair(&self, device: &ID3D12Device) -> Option<()> {
        second_history(&self.second_history, || {
            Self::make_texture(device, self.size, HISTORY_FORMAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, "a history")
        }).map(|_| ())
    }

    fn history(&self, slot: usize) -> Option<&ID3D12Resource> {
        match slot {
            0 => Some(&self.first_history),
            1 => self.second_history.get().and_then(Option::as_ref),
            _ => None,
        }
    }
}

/// What a pass saw of its frame, for the next to tell whether the history
/// follows on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    /// `crate::frame::current` at the pass.
    frame: u64,
    /// The host texture of the output.
    output: usize,
}

/// Whether the history `last` left is the last frame of the output `now`
/// is for: the frame right before, the same output, and no reset asked
/// (the title's, DLSS's, or textures made again).
fn history_follows(last: Option<Seen>, now: Seen, reset: bool) -> bool {
    !reset && last.is_some_and(|l| l.frame.checked_add(1) == Some(now.frame) && l.output == now.output)
}

/// The history between passes.
struct History {
    textures: Option<Arc<Textures>>,
    last: Option<Seen>,
    /// The history (0 or 1) the last pass wrote.
    written: usize,
}

static HISTORY: Mutex<History> = Mutex::new(History { textures: None, last: None, written: 0 });

/// The textures for an output of `size` and `format`: the ones there are
/// if they fit, else new ones (made with no lock held), and whether they
/// are new.
fn textures(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, pair: bool) -> Option<(Arc<Textures>, bool)> {
    let existing = {
        let history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        history.textures.as_ref().filter(|t| t.size == size && t.format == format).cloned()
    };
    if let Some(t) = existing {
        if pair {
            t.ensure_pair(device)?;
        }
        return Some((t, false));
    }
    let made = Arc::new(Textures::make(device, size, format, pair)?);
    tracing::info!(
        size = format_args!("{}x{}", size[0], size[1]),
        format = format.0,
        mode = mode().name(),
        "stabiliser: DLSS's picture stabilised; textures made for the output's size and format"
    );
    let mut history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    history.textures = Some(made.clone());
    history.last = None;
    Some((made, true))
}

/// Frames with no pass after which the textures are let go
/// ([`reclaim_idle`]): about four seconds at 60 frames a second.
const IDLE_FRAMES: u64 = 240;
/// The frame of the last pass that took the textures (0: none yet).
static LAST_PASS: AtomicU64 = AtomicU64::new(0);

/// Whether the textures are let go: another upscaler answers the title, or
/// no pass took them for [`IDLE_FRAMES`] (ray reconstruction runs, neither
/// part runs at the frames, or DLSS dispatches no more).
fn should_reclaim_idle(upscaler: u32, last_pass: u64, now: u64) -> bool {
    upscaler != crate::dlss::DLSS || now.saturating_sub(last_pass) > IDLE_FRAMES
}

/// Lets the textures go where [`should_reclaim_idle`] says so (the host's
/// idle trim, beside `crate::sharpen::reclaim_idle`): lists still running
/// keep theirs through what they hold, and the release waits for the
/// submissions in flight (`crate::host::retire_references`). The next pass
/// makes them again and starts its history anew.
pub(crate) fn reclaim_idle() {
    if !should_reclaim_idle(crate::dlss::upscaler(), LAST_PASS.load(Relaxed), crate::frame::current()) {
        return;
    }
    let Ok(mut history) = HISTORY.try_lock() else { return };
    let Some(textures) = history.textures.take() else { return };
    history.last = None;
    drop(history);
    let mut references = vec![textures.copy.clone(), textures.first_history.clone()];
    references.extend(textures.history(1).cloned());
    crate::host::retire_references(references);
}

/// A frame ray reconstruction upscaled (`crate::dlss` `dispatch`): the next
/// pass starts its history anew.
pub(crate) fn skipped() {
    HISTORY.lock().unwrap_or_else(|e| e.into_inner()).last = None;
}

/// Takes a descriptor slot, restarting temporal history when every slot is
/// still held by an in-flight command list.
fn acquire_slot(ring: &Mutex<RingState<RING>>) -> Option<(usize, Arc<()>)> {
    let slot = ring.lock().unwrap_or_else(|e| e.into_inner()).acquire();
    if slot.is_none() {
        skipped();
    }
    slot
}

/// The motion vectors' grid (the render size, or the output's for
/// display-resolution vectors) and what takes a vector, as the title writes
/// it, to an offset in UV towards the last frame: the scale over the grid
/// (module comment, "Motion vectors").
fn motion_mapping(scale: [f32; 2], render: [u32; 2], upscale: [u32; 2], at_output: bool) -> ([u32; 2], [f32; 2]) {
    let grid = if at_output { upscale } else { render };
    (grid, [scale[0] / grid[0].max(1) as f32, scale[1] / grid[1].max(1) as f32])
}

/// What [`record`] takes of a DLSS super resolution dispatch.
pub(crate) struct Frame {
    /// The host textures of the output and the motion vectors.
    pub(crate) output: *mut c_void,
    pub(crate) vectors: *mut c_void,
    pub(crate) render: [u32; 2],
    pub(crate) upscale: [u32; 2],
    /// The motion vectors' scale, sanitized (`crate::ffx`).
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) vectors_at_output: bool,
    pub(crate) vectors_jittered: bool,
    /// The context's FFX_HDR: the output is linear HDR.
    pub(crate) hdr: bool,
    /// The history was reset for this evaluation (the title's or DLSS's).
    pub(crate) reset: bool,
}

/// A format the shader can read `format`'s texture through and write it
/// with, the same both ways (so values go back as they came); None where
/// the host lacks either.
fn shader_format(device: &ID3D12Device, format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    let read = crate::mvfg::read_format(format);
    (read == crate::mvfg::write_format(format) && crate::sharpen::usable(device, read)).then_some(read)
}

/// The parts a pass runs at a frame: the notch only at the native render
/// size (`native`), the temporal part only with motion vectors the shader
/// can read (`vectors`: a plain 2D texture, not jittered). None: neither
/// runs, and no pass is recorded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Parts {
    notch: bool,
    temporal: bool,
}

fn parts(mode: Mode, native: bool, vectors: bool) -> Option<Parts> {
    let parts = Parts { notch: mode.notch() && native, temporal: mode.temporal() && vectors };
    (parts.notch || parts.temporal).then_some(parts)
}

/// A DLSS super resolution evaluation was recorded into `list`, writing
/// `frame.output` (`crate::dlss` `dispatch`; not called for a frame of ray
/// reconstruction's, which calls [`skipped`]): where the mode asks for it,
/// the pass is recorded behind it (module comment), and the title's state
/// is set again by its next draw or dispatch.
pub(crate) fn record(list: &HostList, state: &mut crate::draw::State, frame: &Frame) {
    let mode = mode();
    if mode == Mode::Off || GIVEN_UP.get().is_some() {
        return;
    }
    // SAFETY: the host textures of the title's output and motion vectors,
    // alive while the title's resources are, through this call.
    let (Some(output), vectors) =
        (unsafe { ID3D12Resource::from_raw_borrowed(&frame.output) }, unsafe { ID3D12Resource::from_raw_borrowed(&frame.vectors) })
    else {
        return;
    };
    // The motion vectors, where the shader can read them: a plain 2D
    // texture, not jittered.
    let vectors = vectors.and_then(|v| {
        // SAFETY: a live resource.
        let d = unsafe { v.GetDesc() };
        let plain = d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D && d.DepthOrArraySize == 1 && d.SampleDesc.Count == 1;
        (plain && !frame.vectors_jittered).then(|| (v, crate::mvfg::read_format(d.Format)))
    });
    let Some(parts) = parts(mode, frame.render == frame.upscale, vectors.is_some()) else {
        // Nothing to do at this frame (a scaled frame with jittered or no
        // vectors): nothing made or recorded, and the next pass starts its
        // history anew.
        skipped();
        return;
    };
    let Some(host) = crate::host::host() else { return };
    let device = &host.device;
    let Some(pass) = pass(device) else { return };
    let Some(pipeline) = pass.pipeline(device) else { return };
    // SAFETY: a live resource.
    let desc = unsafe { output.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.DepthOrArraySize != 1 || desc.SampleDesc.Count != 1 {
        give_up(format!("the output is no plain 2D texture ({desc:?})"));
        return;
    }
    let Some(view_format) = shader_format(device, desc.Format) else {
        give_up(format!("the output's format {} cannot be read and written alike by shaders on this host", desc.Format.0));
        return;
    };
    let size = [desc.Width as u32, desc.Height];
    // Consecutive spatial passes write the same history surface. Do not
    // introduce that extra WAW overlap across the independent compute and
    // graphics queues; only the actual shared-queue route can use one.
    let one_queue = crate::queues::for_kind(D3D12_COMMAND_LIST_TYPE_COMPUTE.0 as u32) == crate::queues::GRAPHICS;
    let pair = needs_history_pair(lazy_history_on(), one_queue, parts.temporal);
    let Some((textures, made)) = textures(device, size, desc.Format, pair) else { return };
    LAST_PASS.store(crate::frame::current(), Relaxed);
    let Some((slot, token)) = acquire_slot(&pass.ring) else {
        // The history is not written this frame: the next pass restarts it.
        #[cfg(feature = "diagnostics")]
        counts::RING_FULL.fetch_add(1, Relaxed);
        return;
    };
    let (follows, read, write) = {
        let mut history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        // The size or mode can change while the second surface is being
        // made. An old texture set cannot update the current history state.
        if !history.textures.as_ref().is_some_and(|kept| Arc::ptr_eq(kept, &textures)) {
            return;
        }
        let now = Seen { frame: crate::frame::current(), output: frame.output as usize };
        let follows = history_follows(history.last, now, frame.reset || made);
        let (read, write) = history_slots(history.written, textures.history(1).is_some());
        history.written = write;
        history.last = Some(now);
        (follows, read, write)
    };
    #[cfg(feature = "diagnostics")]
    if !follows {
        counts::RESTARTS.fetch_add(1, Relaxed);
    }
    let (grid, mv_to_uv) = motion_mapping(frame.vectors_scale, frame.render, frame.upscale, frame.vectors_at_output);
    let temporal = parts.temporal;
    let constants = Constants {
        size,
        mv_size: grid,
        mv_to_uv,
        notch: if parts.notch { NOTCH_STRENGTH } else { 0.0 },
        temporal: if temporal { 1.0 } else { 0.0 },
        flags: (if follows && temporal { HISTORY_VALID } else { 0 })
            | (if frame.hdr { HDR } else { 0 })
            | (if mode.strong() { STRONG } else { 0 }),
    };
    let history_read = read.and_then(|slot| textures.history(slot));
    let history_written = textures.history(write).expect("the selected history surface exists");
    let first = slot * VIEWS;
    let cpu = |at: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + (first + at) * pass.step as usize };
    let read_view = |format| D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1, ..Default::default() },
        },
    };
    let write_view = |format| D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 } },
    };
    let location = |texture: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the location never releases.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let [output_there, output_back] = crate::barriers::around(output, FIRST, LAYOUT_UNORDERED_ACCESS, ACCESS_COPY_SOURCE);
    let [copy_there, copy_back] = crate::barriers::around(&textures.copy, FIRST, LAYOUT_COMMON, ACCESS_COPY_DEST);
    let [history_there, history_back] = crate::barriers::around(history_written, FIRST, LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS);
    let [read_ahead, read_behind] = crate::barriers::global_compute_read();
    crate::cardzones::own(list, "layer: stabilising DLSS's picture");
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "stabiliser (ours): DLSS's output copied, stabilised back into it".to_owned());
    let l = &list.list;
    // SAFETY: an open list; a slot of our ring no list still holds, so its
    // views may be written; the output and the motion vectors, live, and
    // our textures, which the list holds; our heap, root signature and
    // pipeline, live as long as the process; constants of the root
    // signature's count.
    unsafe {
        device.CreateShaderResourceView(&textures.copy, Some(&read_view(view_format)), cpu(0));
        crate::shows::wrote(cpu(0), Some(&textures.copy), "as the stabiliser's view of its copy of the upscaled picture");
        device.CreateShaderResourceView(history_read, Some(&read_view(HISTORY_FORMAT)), cpu(1));
        crate::shows::wrote(cpu(1), history_read, "as the stabiliser's view of its history");
        match vectors {
            Some((v, format)) => {
                device.CreateShaderResourceView(v, Some(&read_view(format)), cpu(2));
                crate::shows::wrote(cpu(2), Some(v), "as the stabiliser's view of the motion vectors");
            }
            None => {
                device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&read_view(NULL_VECTORS)), cpu(2));
                crate::shows::wrote(cpu(2), None, "as the stabiliser's view of no motion vectors");
            }
        }
        device.CreateUnorderedAccessView(output, None::<&ID3D12Resource>, Some(&write_view(view_format)), cpu(3));
        crate::shows::wrote(cpu(3), Some(output), "as the stabiliser's view of the upscaled picture");
        device.CreateUnorderedAccessView(history_written, None::<&ID3D12Resource>, Some(&write_view(HISTORY_FORMAT)), cpu(4));
        crate::shows::wrote(cpu(4), Some(history_written), "as the stabiliser's view of its next history");
        crate::barriers::record_global(list, None, &[output_there, copy_there]);
        l.CopyTextureRegion(&location(&textures.copy), 0, 0, 0, &location(output), None);
        crate::barriers::record_global(list, Some(&read_ahead), &[output_back, copy_back, history_there]);
        l.SetDescriptorHeaps(&[Some(pass.views.clone())]);
        l.SetComputeRootSignature(&pass.root);
        l.SetPipelineState(pipeline);
        l.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const constants).cast(), 0);
        l.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu + (first * pass.step as usize) as u64 });
        l.Dispatch(size[0].div_ceil(TILE), size[1].div_ceil(TILE), 1);
        crate::barriers::record_global(list, Some(&read_behind), &[history_back]);
    }
    // The list holds the slot and our textures until it is reset.
    list.hold(Box::new((token, textures)));
    state.after_foreign(list);
    if !USED.swap(true, Relaxed) {
        tracing::info!(
            mode = mode.name(),
            notch = constants.notch > 0.0,
            temporal,
            hdr = frame.hdr,
            "stabiliser: first pass on DLSS's picture"
        );
    }
    #[cfg(feature = "diagnostics")]
    counts::PASSES.fetch_add(1, Relaxed);
}

/// For the settings menu: what the stabiliser does, or why nothing.
pub fn status() -> String {
    if mode() == Mode::Off {
        return larp_core::i18n::text("status.stabilise_off").to_owned();
    }
    if let Some(why) = GIVEN_UP.get() {
        return larp_core::i18n::format("status.stabilise_failed", &[why]);
    }
    if crate::dlss::upscaler() != crate::dlss::DLSS {
        return larp_core::i18n::text("status.stabilise_not_dlss").to_owned();
    }
    if crate::rr::running() {
        return larp_core::i18n::text("status.stabilise_rr").to_owned();
    }
    larp_core::i18n::format("status.stabilise_running", &[&mode().name()])
}

/// The report's line (diagnostics builds), once a pass has been recorded.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    if !USED.load(Relaxed) {
        return;
    }
    tracing::debug!(
        "  stabiliser (on DLSS's picture) per frame: {:.2} passes; {} history restarts, {} passes left out for a full \
         ring since the last line; mode {}{}",
        counts::PASSES.swap(0, Relaxed) as f64 / frames,
        counts::RESTARTS.swap(0, Relaxed),
        counts::RING_FULL.swap(0, Relaxed),
        mode().name(),
        GIVEN_UP.get().map_or(String::new(), |why| format!("; given up: {why}")),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stabilise_hlsl_compiles_under_fxc() {
        let code = crate::host::compile(&source(), windows::core::s!("main"), windows::core::s!("cs_5_1"));
        let code = code.unwrap_or_else(|e| panic!("the stabiliser's pass does not compile: {e}"));
        assert!(!code.is_empty());
    }

    #[test]
    fn the_shader_calls_no_intrinsic_wines_compiler_lacks() {
        // vkd3d-shader, Wine's own d3dcompiler_47, fails the whole compile on these.
        for missing in ["isnan(", "ByteAddressBuffer"] {
            assert!(!SHADER.contains(missing), "{missing}");
        }
    }

    #[test]
    fn the_shader_reads_the_constants_in_the_structs_order() {
        let fields = ["uint2 size;", "uint2 mv_size;", "float2 mv_to_uv;", "float notch;", "float temporal;", "uint flags;"];
        let at: Vec<usize> = fields.iter().map(|f| SHADER.find(f).unwrap_or_else(|| panic!("{f} missing"))).collect();
        assert!(at.windows(2).all(|w| w[0] < w[1]), "the cbuffer's order changed: {at:?}");
        assert!(SHADER.contains("static const uint HISTORY = 1;") && HISTORY_VALID == 1);
        assert!(SHADER.contains("static const uint HDR = 2;") && HDR == 2);
        assert!(SHADER.contains("static const uint STRONG = 4;") && STRONG == 4);
        assert!(SHADER.contains("#define TILE 16") && TILE == 16);
    }

    #[test]
    fn every_define_the_shader_uses_is_given_once() {
        let text = source();
        for name in ["NOTCH_LOW", "NOTCH_HIGH", "NOTCH_FLOOR", "FLICKER_RATE", "FLICKER_FADE", "FLICKER_FLOOR", "STILL_PIXELS", "LEAST_ALPHA", "MOTION_PIXELS", "SPREAD_START", "SPREAD_RANGE", "STRONG_NOTCH_LOW", "STRONG_NOTCH_HIGH", "FLICKER_BIAS", "STRONG_FLICKER_BIAS", "STRONG_STILL_PIXELS", "STRONG_MOTION_PIXELS"] {
            assert_eq!(text.matches(&format!("#define {name} ")).count(), 1, "{name}");
            assert!(SHADER.contains(name), "{name} is not used by the shader");
        }
        assert!(text.contains("#define NOTCH_LOW 0.45\n"), "a float HLSL reads: {}", &text[..60]);
    }

    fn seen(frame: u64, output: usize) -> Option<Seen> {
        Some(Seen { frame, output })
    }

    #[test]
    fn the_history_follows_only_the_frame_right_before_at_the_same_output() {
        let now = Seen { frame: 10, output: 0x1000 };
        assert!(history_follows(seen(9, 0x1000), now, false), "the frame before");
        assert!(!history_follows(None, now, false), "first use, or restarted (after ray reconstruction, made again, off)");
        assert!(!history_follows(seen(9, 0x1000), now, true), "a reset of the title's or DLSS's");
        assert!(!history_follows(seen(8, 0x1000), now, false), "a frame skipped");
        assert!(!history_follows(seen(10, 0x1000), now, false), "a second dispatch in one frame");
        assert!(!history_follows(seen(9, 0x2000), now, false), "another output");
        assert!(!history_follows(seen(u64::MAX, 0x1000), Seen { frame: 0, output: 0x1000 }, false), "no wrap");
    }

    #[test]
    fn a_frame_neither_part_runs_at_records_no_pass() {
        let both = Some(Parts { notch: true, temporal: true });
        assert_eq!(parts(Mode::On, true, true), both);
        assert_eq!(parts(Mode::Strong, true, true), both);
        assert_eq!(parts(Mode::On, false, false), None, "scaled, jittered vectors");
        assert_eq!(parts(Mode::Strong, false, false), None, "scaled, jittered vectors");
        assert_eq!(parts(Mode::Notch, false, true), None, "the notch alone at a scaled size");
        assert_eq!(parts(Mode::Temporal, true, false), None, "the temporal part alone with no usable vectors");
        assert_eq!(parts(Mode::Off, true, true), None);
        assert_eq!(parts(Mode::On, false, true), Some(Parts { notch: false, temporal: true }), "scaled");
        assert_eq!(parts(Mode::On, true, false), Some(Parts { notch: true, temporal: false }), "native, jittered");
    }

    #[test]
    fn the_textures_go_when_no_pass_took_them_for_a_while() {
        let dlss = crate::dlss::DLSS;
        assert!(!should_reclaim_idle(dlss, 1000, 1000), "a pass this frame");
        assert!(!should_reclaim_idle(dlss, 1000, 1000 + IDLE_FRAMES), "a lone frame or a few without a pass");
        assert!(should_reclaim_idle(dlss, 1000, 1001 + IDLE_FRAMES), "ray reconstruction, or nothing to do, for a while");
        assert!(should_reclaim_idle(crate::dlss::FSR, 1000, 1000), "another upscaler");
        assert!(should_reclaim_idle(0, 1000, 1000), "the title's own upscaler");
        assert!(!should_reclaim_idle(dlss, 1000, 5), "no wrap");
    }

    #[test]
    fn a_skipped_frame_restarts_the_history() {
        // `skipped` and `ask(Off)` clear what `history_follows` is asked
        // with. (The one test of the process-wide mode and history.)
        HISTORY.lock().unwrap().last = seen(9, 0x1000);
        skipped();
        assert_eq!(HISTORY.lock().unwrap().last, None);
        let ring = Mutex::new(RingState::<RING>::new());
        let held = {
            let mut ring = ring.lock().unwrap();
            (0..RING)
                .map(|_| ring.acquire().expect("a free slot"))
                .collect::<Vec<_>>()
        };
        HISTORY.lock().unwrap().last = seen(9, 0x1000);
        assert!(
            acquire_slot(&ring).is_none(),
            "all descriptor slots remain in flight"
        );
        assert_eq!(
            HISTORY.lock().unwrap().last,
            None,
            "a dropped pass must restart history"
        );
        drop(held);
        HISTORY.lock().unwrap().last = seen(9, 0x1000);
        ask(Mode::Off);
        assert_eq!(HISTORY.lock().unwrap().last, None);
        assert_eq!(mode(), Mode::Off);
        ask(Mode::DEFAULT);
        assert_eq!(mode(), Mode::On);
    }

    /// The pixel `p` (centre, output pixels) reprojected as the shader does:
    /// its UV plus the vector times `mv_to_uv`, back in output pixels.
    fn previous_pixel(p: [f32; 2], mv: [f32; 2], mv_to_uv: [f32; 2], size: [u32; 2]) -> [f32; 2] {
        [0, 1].map(|i| ((p[i] / size[i] as f32) + mv[i] * mv_to_uv[i]) * size[i] as f32)
    }

    #[test]
    fn a_vector_points_from_this_frame_to_the_last_in_render_pixels() {
        // Native: a vector of (+4, -2) render pixels at (100.5, 50.5): the
        // last frame showed this point at (104.5, 48.5) (last(p + m) =
        // this(p), +y down, as the layer's frame generation reads them).
        let (grid, to_uv) = motion_mapping([1.0, 1.0], [2560, 1440], [2560, 1440], false);
        assert_eq!(grid, [2560, 1440]);
        let prev = previous_pixel([100.5, 50.5], [4.0, -2.0], to_uv, [2560, 1440]);
        assert!((prev[0] - 104.5).abs() < 1e-3 && (prev[1] - 48.5).abs() < 1e-3, "{prev:?}");
        // Half the render size: 2 render pixels are 4 output pixels.
        let (grid, to_uv) = motion_mapping([1.0, 1.0], [1280, 720], [2560, 1440], false);
        assert_eq!(grid, [1280, 720]);
        let prev = previous_pixel([100.5, 50.5], [2.0, 1.0], to_uv, [2560, 1440]);
        assert!((prev[0] - 104.5).abs() < 1e-3 && (prev[1] - 52.5).abs() < 1e-3, "{prev:?}");
        // Display-resolution vectors are in output pixels; a scale of 2
        // doubles them.
        let (grid, to_uv) = motion_mapping([2.0, 2.0], [1280, 720], [2560, 1440], true);
        assert_eq!(grid, [2560, 1440]);
        let prev = previous_pixel([100.5, 50.5], [1.0, -1.0], to_uv, [2560, 1440]);
        assert!((prev[0] - 102.5).abs() < 1e-3 && (prev[1] - 48.5).abs() < 1e-3, "{prev:?}");
        // A grid of 0 never divides by 0.
        assert!(motion_mapping([1.0, 1.0], [0, 0], [0, 0], false).1.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn the_settings_values_name_the_modes_and_unset_is_on() {
        assert_eq!(Mode::of_value(None), Mode::On);
        assert_eq!(Mode::of_value(Some(0.0)), Mode::Off);
        assert_eq!(Mode::of_value(Some(1.0)), Mode::Notch);
        assert_eq!(Mode::of_value(Some(2.0)), Mode::Temporal);
        assert_eq!(Mode::of_value(Some(3.0)), Mode::On);
        assert_eq!(Mode::of_value(Some(4.0)), Mode::Strong);
        // A number no choice has, and one that is no number: the default.
        assert_eq!(Mode::of_value(Some(5.0)), Mode::On);
        assert_eq!(Mode::of_value(Some(f64::NAN)), Mode::On);
        assert!(Mode::Strong.notch() && Mode::Strong.temporal() && Mode::Strong.strong());
        assert!(!Mode::On.strong());
        assert!(Mode::Notch.notch() && !Mode::Notch.temporal() && !Mode::Notch.strong());
        assert!(!Mode::Temporal.notch() && Mode::Temporal.temporal() && !Mode::Temporal.strong());
        assert!(Mode::On.notch() && Mode::On.temporal());
        assert!(!Mode::Off.notch() && !Mode::Off.temporal() && !Mode::Off.strong());
        for m in [Mode::Off, Mode::Notch, Mode::Temporal, Mode::On, Mode::Strong] {
            assert_eq!(Mode::of_bits(m as u8), m, "{}", m.name());
        }
    }

    /// The notch on a luma image (tone-mapped, row-major, `w` wide), as the
    /// shader defines it, in its direct 7x7 form (the shader sums it in two
    /// passes, rows then columns), edges clamped.
    mod model {
        const L: [f32; 7] = [1.0, 6.0, 15.0, 20.0, 15.0, 6.0, 1.0];

        pub(super) fn notch(y: &[f32], w: usize, h: usize) -> Vec<f32> {
            let at = |x: isize, v: isize| y[v.clamp(0, h as isize - 1) as usize * w + x.clamp(0, w as isize - 1) as usize];
            let sign = |i: isize| if i % 2 == 0 { 1.0 } else { -1.0 };
            (0..h * w)
                .map(|n| {
                    let (x, v) = ((n % w) as isize, (n / w) as isize);
                    let (mut lp, mut m2, mut nh, mut nv, mut nd) = (0.0f32, 0.0, 0.0, 0.0, 0.0);
                    for j in -3isize..=3 {
                        for i in -3isize..=3 {
                            let weight = L[(i + 3) as usize] * L[(j + 3) as usize] / 4096.0;
                            let s = at(x + i, v + j);
                            lp += weight * s;
                            m2 += weight * s * s;
                            nh += weight * sign(i) * s;
                            nv += weight * sign(j) * s;
                            nd += weight * sign(i + j) * s;
                        }
                    }
                    let variance = (m2 - lp * lp).max(0.0);
                    let coherence = (nh * nh + nv * nv + nd * nd) / (variance + super::NOTCH_FLOOR);
                    let t = ((coherence - super::NOTCH_LOW) / (super::NOTCH_HIGH - super::NOTCH_LOW)).clamp(0.0, 1.0);
                    let k = super::NOTCH_STRENGTH * t * t * (3.0 - 2.0 * t);
                    at(x, v) - k * (nh + nv + nd)
                })
                .collect()
        }
    }

    const W: usize = 32;
    const H: usize = 32;

    fn image(f: impl Fn(usize, usize) -> f32) -> Vec<f32> {
        (0..W * H).map(|n| f(n % W, n / W)).collect()
    }

    /// The pattern's amplitude left in the image's middle (8 pixels from
    /// each edge): the largest distance from `base`.
    fn left(after: &[f32], base: impl Fn(usize, usize) -> f32) -> f32 {
        (8..H - 8).flat_map(|v| (8..W - 8).map(move |x| (x, v))).map(|(x, v)| (after[v * W + x] - base(x, v)).abs()).fold(0.0, f32::max)
    }

    #[test]
    fn the_notch_takes_out_period_two_patterns() {
        let mean = 0.4;
        let amplitude = 0.1;
        let patterns: [(&str, fn(usize, usize) -> f32); 4] = [
            ("checker", |x, v| if (x + v) % 2 == 0 { 1.0 } else { -1.0 }),
            ("columns", |x, _| if x % 2 == 0 { 1.0 } else { -1.0 }),
            ("rows", |_, v| if v % 2 == 0 { 1.0 } else { -1.0 }),
            // One pixel of each 2x2 quad lit: all three period-2 parts.
            ("one in four", |x, v| if x % 2 == 0 && v % 2 == 0 { 3.0 } else { -1.0 }),
        ];
        for (name, pattern) in patterns {
            let before = image(|x, v| mean + amplitude * pattern(x, v));
            let peak = left(&before, |_, _| mean);
            let after = model::notch(&before, W, H);
            let rest = left(&after, |_, _| mean);
            assert!(rest < 0.05 * peak, "{name}: {rest} of {peak} left");
        }
    }

    #[test]
    fn the_notch_keeps_lines_dots_and_smooth_detail() {
        let base = 0.3;
        // A one-pixel line, vertical and diagonal, and a dot: at least 90%
        // of their contrast against the ground stays.
        let shapes: [(&str, fn(usize, usize) -> bool); 4] = [
            ("vertical line", |x, _| x == 16),
            ("horizontal line", |_, v| v == 16),
            ("diagonal line", |x, v| x == v),
            ("dot", |x, v| x == 16 && v == 16),
        ];
        for (name, on) in shapes {
            let before = image(|x, v| if on(x, v) { base + 0.4 } else { base });
            let after = model::notch(&before, W, H);
            let contrast = |img: &[f32]| img[16 * W + 16] - img[16 * W + 13].min(img[13 * W + 16]);
            assert!(contrast(&after) >= 0.9 * contrast(&before), "{name}: {} of {}", contrast(&after), contrast(&before));
        }
        // A gradient and low-frequency grain change by less than 1%.
        let smooth: [(&str, fn(usize, usize) -> f32); 2] = [
            ("gradient", |x, v| 0.2 + 0.01 * x as f32 + 0.005 * v as f32),
            ("grain", |x, v| {
                let (x, v) = (x as f32, v as f32);
                0.4 + 0.08 * (x * 0.9).sin() * (v * 0.7).cos() + 0.05 * ((x + 2.0 * v) * 0.45).sin()
            }),
        ];
        for (name, f) in smooth {
            let before = image(f);
            let after = model::notch(&before, W, H);
            let worst = before.iter().zip(&after).map(|(b, a)| (a - b).abs() / b).fold(0.0, f32::max);
            assert!(worst < 0.01, "{name}: changed by {worst}");
        }
    }

    #[test]
    fn the_notch_takes_stipple_out_of_a_textured_surface_only_where_it_dominates() {
        // A checker stipple of 20% on a smooth texture: taken out.
        let ground = |x: usize, v: usize| 0.4 + 0.04 * (x as f32 * 0.5).sin() + 0.03 * (v as f32 * 0.4).cos();
        let stippled = image(|x, v| ground(x, v) * if (x + v) % 2 == 0 { 1.2 } else { 0.8 });
        let after = model::notch(&stippled, W, H);
        let rest = left(&after, ground);
        assert!(rest < 0.1 * left(&stippled, ground), "{rest} left");
    }

    /// A device: the software one where there is one (the same arithmetic
    /// on every machine), else the machine's; none where there is neither.
    fn device() -> Option<ID3D12Device> {
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter, IDXGIFactory4};
        let mut device: Option<ID3D12Device> = None;
        // SAFETY: plain queries and creation, into out pointers of ours.
        unsafe {
            let warp: Option<IDXGIAdapter> = CreateDXGIFactory1::<IDXGIFactory4>().ok().and_then(|f| f.EnumWarpAdapter().ok());
            if let Some(warp) = warp
                && D3D12CreateDevice(&warp, D3D_FEATURE_LEVEL_11_0, &mut device).is_ok()
            {
                return device;
            }
            D3D12CreateDevice(None, D3D_FEATURE_LEVEL_11_0, &mut device).ok()?;
        }
        device
    }

    /// Runs the pass's shader once on `device` over a `W` x `H` picture of
    /// RGBA32F `pixels` (the output and its copy alike), the notch alone,
    /// no history read: the output and the history seed read back.
    fn run_notch(device: &ID3D12Device, pixels: &[[f32; 4]], single: bool) -> (Vec<[f32; 4]>, Vec<[u16; 4]>) {
        use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
        const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R32G32B32A32_FLOAT;
        let pitch = (W * 16) as u32;
        assert_eq!(pitch % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT, 0);
        let bytes = u64::from(pitch) * H as u64;
        let pass = Pass::new(device).expect("the pass's heap and root signature");
        let pipeline = pass.make(device).expect("the pass's pipeline");
        let heap = |kind| D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
        let texture = |format, flags, state| {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: W as u64,
                Height: H as u32,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: flags,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain creation into an out pointer of ours.
            unsafe { device.CreateCommittedResource(&heap(D3D12_HEAP_TYPE_DEFAULT), D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }
                .expect("a texture");
            made.expect("a texture")
        };
        let buffer = |kind, state| {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: as above.
            unsafe { device.CreateCommittedResource(&heap(kind), D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }
                .expect("a buffer");
            made.expect("a buffer")
        };
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let copy = texture(FORMAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
        let output = texture(FORMAT, uav, D3D12_RESOURCE_STATE_COPY_DEST);
        let history_read = (!single).then(|| texture(HISTORY_FORMAT, uav, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
        let history_written = texture(HISTORY_FORMAT, uav, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let readback = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let readback_history = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
            Offset: 0,
            Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: FORMAT, Width: W as u32, Height: H as u32, Depth: 1, RowPitch: pitch },
        };
        let history_pitch = (W * 8) as u32;
        assert_eq!(history_pitch % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT, 0);
        let in_buffer = |b: &ID3D12Resource, footprint| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: a borrowed pointer the location never releases.
            pResource: unsafe { std::mem::transmute_copy(b) },
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let whole = |t: &ID3D12Resource| D3D12_TEXTURE_COPY_LOCATION {
            // SAFETY: as above.
            pResource: unsafe { std::mem::transmute_copy(t) },
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
        };
        let transition = |t: &ID3D12Resource, from, to| D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: as above.
                    pResource: unsafe { std::mem::transmute_copy(t) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: from,
                    StateAfter: to,
                }),
            },
        };
        let constants = Constants {
            size: [W as u32, H as u32],
            mv_size: [W as u32, H as u32],
            mv_to_uv: [1.0 / W as f32, 1.0 / H as f32],
            notch: NOTCH_STRENGTH,
            temporal: 0.0,
            flags: HDR,
        };
        let cpu = |at: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: pass.cpu + at * pass.step as usize };
        let read = |format| D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } },
        };
        let write = |format| D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_UAV::default() },
        };
        // SAFETY: a live device; the queue, list and fence are ours; every
        // resource lives to the end of the function, past the fence's wait;
        // the mapped ranges are the buffers' own.
        unsafe {
            let mut mapped = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut mapped)).expect("the upload buffer mapped");
            for (row, chunk) in pixels.chunks(W).enumerate() {
                let at = mapped.cast::<u8>().add(row * pitch as usize).cast::<[f32; 4]>();
                std::ptr::copy_nonoverlapping(chunk.as_ptr(), at, W);
            }
            upload.Unmap(0, None);
            device.CreateShaderResourceView(&copy, Some(&read(FORMAT)), cpu(0));
            device.CreateShaderResourceView(history_read.as_ref(), Some(&read(HISTORY_FORMAT)), cpu(1));
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&read(NULL_VECTORS)), cpu(2));
            device.CreateUnorderedAccessView(&output, None::<&ID3D12Resource>, Some(&write(FORMAT)), cpu(3));
            device.CreateUnorderedAccessView(&history_written, None::<&ID3D12Resource>, Some(&write(HISTORY_FORMAT)), cpu(4));
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).expect("a queue");
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).expect("an allocator");
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).expect("a list");
            list.CopyTextureRegion(&whole(&copy), 0, 0, 0, &in_buffer(&upload, footprint), None);
            list.CopyTextureRegion(&whole(&output), 0, 0, 0, &in_buffer(&upload, footprint), None);
            list.ResourceBarrier(&[
                transition(&copy, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&output, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
            if let Some(history) = &history_read {
                list.ResourceBarrier(&[transition(history, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE)]);
            }
            list.SetDescriptorHeaps(&[Some(pass.views.clone())]);
            list.SetComputeRootSignature(&pass.root);
            list.SetPipelineState(&pipeline);
            list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const constants).cast(), 0);
            list.SetComputeRootDescriptorTable(1, D3D12_GPU_DESCRIPTOR_HANDLE { ptr: pass.gpu });
            list.Dispatch((W as u32).div_ceil(TILE), (H as u32).div_ceil(TILE), 1);
            list.ResourceBarrier(&[
                transition(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
                transition(&history_written, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            ]);
            list.CopyTextureRegion(&in_buffer(&readback, footprint), 0, 0, 0, &whole(&output), None);
            let history_footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: HISTORY_FORMAT, Width: W as u32, Height: H as u32, Depth: 1, RowPitch: history_pitch,
                },
            };
            list.CopyTextureRegion(&in_buffer(&readback_history, history_footprint), 0, 0, 0, &whole(&history_written), None);
            list.Close().expect("the list closed");
            queue.ExecuteCommandLists(&[Some(list.cast().expect("a command list"))]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).expect("a fence");
            queue.Signal(&fence, 1).expect("the fence signalled");
            let event = CreateEventW(None, false, false, None).expect("an event");
            fence.SetEventOnCompletion(1, event).expect("the fence's event");
            // Bounded: a hung pass fails the test instead of hanging it.
            assert_eq!(WaitForSingleObject(event, 30_000).0, 0, "the pass did not finish in 30 s");
            let _ = windows::Win32::Foundation::CloseHandle(event);
            let mut mapped = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut mapped)).expect("the read-back buffer mapped");
            let mut out = vec![[0.0; 4]; W * H];
            for (row, chunk) in out.chunks_mut(W).enumerate() {
                let at = mapped.cast::<u8>().add(row * pitch as usize).cast::<[f32; 4]>();
                std::ptr::copy_nonoverlapping(at, chunk.as_mut_ptr(), W);
            }
            readback.Unmap(0, None);
            readback_history.Map(0, None, Some(&mut mapped)).expect("the history read-back buffer mapped");
            let mut history = vec![[0u16; 4]; W * H];
            for (row, chunk) in history.chunks_mut(W).enumerate() {
                let at = mapped.cast::<u8>().add(row * history_pitch as usize).cast::<[u16; 4]>();
                std::ptr::copy_nonoverlapping(at, chunk.as_mut_ptr(), W);
            }
            readback_history.Unmap(0, None);
            (out, history)
        }
    }

    #[test]
    fn the_shader_notches_as_the_model_does() {
        let Some(device) = device() else {
            eprintln!("skipped: no D3D12 device, not even the software one");
            return;
        };
        // Tone-mapped grey: a checker (left), stripes, a one-pixel line and
        // a dot on a gradient (right), so the tiles' seams cross all of them.
        let luma = image(|x, v| match (x, v) {
            (0..12, _) => 0.4 + if (x + v) % 2 == 0 { 0.1 } else { -0.1 },
            (12..18, _) => 0.5 + if v % 2 == 0 { 0.05 } else { -0.05 },
            (24, _) => 0.8,
            (28, 20) => 0.9,
            _ => 0.2 + 0.01 * v as f32,
        });
        // The linear grey whose tone-mapped value that is: y / (1 - y).
        let pixels: Vec<[f32; 4]> = luma.iter().map(|&y| {
            let c = y / (1.0 - y);
            [c, c, c, 0.25]
        }).collect();
        let (got, history) = run_notch(&device, &pixels, false);
        let (lazy, lazy_seed) = run_notch(&device, &pixels, true);
        assert_eq!(lazy, got, "a null history SRV must not change any notch output pixel");
        assert_eq!(lazy_seed, history, "the written RGBA16F seed is bit-identical");
        assert!(history.iter().any(|pixel| pixel[0] != 0), "the shader must write a nonempty history");
        let want = model::notch(&luma, W, H);
        let mut changed = 0;
        for (n, (g, w)) in got.iter().zip(&want).enumerate() {
            let t = g[0] / (1.0 + g[0]);
            assert!((t - w).abs() < 1e-4, "pixel {n} ({}, {}): shader {t}, model {w}", n % W, n / W);
            assert!(g[0] == g[1] && g[1] == g[2], "pixel {n}: grey stays grey: {g:?}");
            assert_eq!(g[3], 0.25, "pixel {n}: the output's alpha is kept");
            changed += usize::from(g != &pixels[n]);
        }
        // The positive control: the checker and the stripes were changed.
        assert!(changed >= 6 * H, "only {changed} pixels changed");
    }
}
