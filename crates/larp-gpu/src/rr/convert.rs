//! The guides DLSS Ray Reconstruction reads, made from the title's G-buffer
//! by one compute pass of ours ahead of the upscaler's dispatch, in the
//! title's list ([`record`]) or in one that runs just ahead of it
//! ([`Prelude`]): diffuse albedo, specular albedo, and the world-space normal
//! with the roughness in its alpha, three RGBA16F textures at the render
//! size. A prelude whose targets cannot be read at its submission writes the
//! guides' defaults instead ([`CLEAR_ONLY`]): the evaluation behind it reads
//! them whatever became of the targets, and guides just made hold nothing.
//!
//! Optionally outputs a specular hit-distance guide (`R16_FLOAT`) from the
//! title's opaque reflection tile (`rr::hit`); no current-frame colour bias mask.
//!
//! The pass's root signature, pipeline and descriptor heap are made once,
//! at the first pass; a failure is said once and every later frame goes
//! without guides ([`super::Fallback::Conversion`]). Its views live in a
//! ring of [`RING`] slots of one shader-visible heap: a slot is taken only
//! when no list still holds it, and with every slot held the frame goes
//! without guides ([`super::Fallback::RingFull`]); the ring never grows.
//! The guides rest in the common layout, which holds the upscaler's read,
//! and are taken to the unordered access layout and back around the pass.
//!
//! The first guides of a run are made only while the card has room for them
//! and something besides ([`admit`]). Once there, they go on a full card only
//! while no frame uses them ([`check_pressure`]). They are made with no lock
//! held, so what lets them go meanwhile also refuses the ones being made
//! ([`GuidesState`]).

use std::sync::atomic::{AtomicBool, Ordering::{Acquire, Relaxed, Release}};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::Fallback;
use crate::barriers::{
    ACCESS_UNORDERED_ACCESS, Global, LAYOUT_COMMON, ReadBracket, Texture, WHOLE,
};
use crate::host::HostList;
use crate::resource::HostTexture;
use crate::ring::RingState;

/// The pass: three reads of the title's targets (albedo, normals with
/// gloss, specular) plus optional reflection hit distance and ownership map,
/// up to four writes.
const SOURCE: &str = r#"
cbuffer Constants : register(b0)
{
    uint width;
    uint height;
    float nov;
    uint has_camera;
    float3 right;
    float scale_x;
    float3 up;
    float scale_y;
    float3 back;
    uint flags;
};

static const uint DECODE_SRGB = 1;
static const uint CLEAR_ONLY = 2;
static const uint HAS_HIT = 4;
static const uint HALF_HIT = 8;
static const uint CLEAR_HIT = 16;
static const float FAR_HIT = 65504.0;
static const uint OWNER_UNTRACED_BIT = 0x20000000u;

Texture2D<float4> albedo_in : register(t0);
Texture2D<float4> normals_rough_in : register(t1);
Texture2D<float4> specular_in : register(t2);
Texture2D<float2> hit_in : register(t3);
Texture2D<uint> owner_in : register(t4);
RWTexture2D<float4> albedo_out : register(u0);
RWTexture2D<float4> specular_out : register(u1);
RWTexture2D<float4> normals_out : register(u2);
RWTexture2D<float> hit_out : register(u3);

// The inverse of the sRGB transfer function (IEC 61966-2-1), as an sRGB
// view's read applies it.
float3 srgb_to_linear(float3 c)
{
    return c <= 0.04045 ? c / 12.92 : pow(max(c + 0.055, 0.0) / 1.055, 2.4);
}

// The normal's 24 bits from three UNORM bytes (green lowest), X in the
// low 12 bits and Y in the high 12, each mapped to [-1, 1], then the
// octahedron's lower half folded back.
float3 oct24(float3 gba)
{
    uint3 b = (uint3)round(saturate(gba) * 255.0);
    uint p = b.x | (b.y << 8) | (b.z << 16);
    float2 e = float2(p & 0xfff, (p >> 12) & 0xfff) / 2047.5 - 1.0;
    float3 n = float3(e, 1.0 - abs(e.x) - abs(e.y));
    if (n.z < 0.0)
    {
        n.xy = (1.0 - abs(n.yx)) * float2(n.x >= 0.0 ? 1.0 : -1.0, n.y >= 0.0 ? 1.0 : -1.0);
    }
    float length_squared = dot(n, n);
    return length_squared > 1e-12 ? n * rsqrt(length_squared) : float3(0.0, 0.0, 1.0);
}

// Decode one packed hit/owner sample from live GPU readback observations
// (`vice-city-downtown-1`, `frame=3000`, 45,765 traced px = 8.43%):
// - bit 29 (`0x20000000`) == 0 marks traced primary reflections; `0xFFFFFFFF`
//   and `0xA...` words mark empty or non-primary pixels and yield 0.0 (no info).
// - `.x` is consistent with world-space meters (`0.34..1882.0`, 0 NaN/Inf on
//   traced pixels), with `-1.0` as the sole negative value (ray miss sentinel ->
//   `FAR_HIT`).
// - `.y` is a secondary filter/variance term (`+inf` on most traced pixels) and
//   is ignored.
// - Half-resolution mode searches the 3x3 neighborhood around `xy >> 1` (~3 px
//   max radius) for the closest traced owner (`bits 24..25`) whose full-res
//   G-buffer normal agrees (`dot > 0.92`).
// Untraced pixels, invalid samples, and `CLEAR_HIT` frames write 0.0 because
// NVIDIA's DLSS-RR guide defines no universal no-information sentinel and 0.0
// avoids fabricating a 65504 m far reflection across unmeasured regions.
bool decode_hit_sample(float d, uint packed_owner, out float out_dist)
{
    out_dist = 0.0;
    if ((packed_owner & OWNER_UNTRACED_BIT) != 0u)
    {
        return false;
    }
    if ((asuint(d) & 0x7f800000u) == 0x7f800000u)
    {
        return false;
    }
    if (d < 0.0 || d >= FAR_HIT)
    {
        out_dist = FAR_HIT;
        return true;
    }
    if (d > 0.0)
    {
        out_dist = d;
        return true;
    }
    return false;
}

float read_hit_distance(uint2 xy, float3 n)
{
    if ((flags & HALF_HIT) == 0)
    {
        int3 src = int3(xy, 0);
        uint packed_owner = owner_in.Load(src);
        float d = hit_in.Load(src).x;
        float decoded;
        return decode_hit_sample(d, packed_owner, decoded) ? decoded : 0.0;
    }
    uint grid_w, grid_h;
    hit_in.GetDimensions(grid_w, grid_h);
    int2 grid = int2(grid_w, grid_h);
    int2 base = int2(xy >> 1);
    float best_dist_sq = 1e9;
    float result = 0.0;
    [unroll]
    for (int oy = -1; oy <= 1; ++oy)
    {
        [unroll]
        for (int ox = -1; ox <= 1; ++ox)
        {
            int2 sp = base + int2(ox, oy);
            if (sp.x < 0 || sp.y < 0 || sp.x >= grid.x || sp.y >= grid.y)
            {
                continue;
            }
            uint packed_owner = owner_in.Load(int3(sp, 0));
            float d = hit_in.Load(int3(sp, 0)).x;
            float decoded;
            if (!decode_hit_sample(d, packed_owner, decoded))
            {
                continue;
            }
            int2 owner_xy = sp * 2 + int2((packed_owner >> 24) & 1u, (packed_owner >> 25) & 1u);
            if (owner_xy.x < 0 || owner_xy.y < 0 || owner_xy.x >= int(width) || owner_xy.y >= int(height))
            {
                continue;
            }
            float4 owner_texel = normals_rough_in.Load(int3(owner_xy, 0));
            if (!any(owner_texel.gba))
            {
                continue;
            }
            float3 owner_n = oct24(owner_texel.gba);
            if (dot(n, owner_n) <= 0.92)
            {
                continue;
            }
            float2 delta = float2(owner_xy) - float2(xy);
            float dist_sq = dot(delta, delta);
            if (dist_sq < best_dist_sq)
            {
                best_dist_sq = dist_sq;
                result = decoded;
            }
        }
    }
    return result;
}

// NVIDIA's DLSS-RR integration guide, appendix "Specular Albedo
// Calculation" [Ray Tracing Gems, chapter 32]. One change: the guide takes
// abs(NoV) alone; the saturate keeps a unit dot product that rounds past 1
// inside the range the fit was made over.
float3 EnvBRDFApprox2(float3 SpecularColor, float alpha, float NoV)
{
    NoV = saturate(abs(NoV));
    float4 X;
    X.x = 1.f;
    X.y = NoV;
    X.z = NoV * NoV;
    X.w = NoV * X.z;
    float4 Y;
    Y.x = 1.f;
    Y.y = alpha;
    Y.z = alpha * alpha;
    Y.w = alpha * Y.z;
    float2x2 M1 = float2x2(0.99044f, -1.28514f, 1.29678f, -0.755907f);
    float3x3 M2 = float3x3(1.f, 2.92338f, 59.4188f, 20.3225f, -27.0302f, 222.592f, 121.563f, 626.13f, 316.627f);
    float2x2 M3 = float2x2(0.0365463f, 3.32707, 9.0632f, -9.04756);
    float3x3 M4 = float3x3(1.f, 3.59685f, -1.36772f, 9.04401f, -16.3174f, 9.22949f, 5.56589f, 19.7886f, -20.2123f);
    float bias = dot(mul(M1, X.xy), Y.xy) * rcp(dot(mul(M2, X.xyw), Y.xyw));
    float scale = dot(mul(M3, X.xy), Y.xy) * rcp(dot(mul(M4, X.xzw), Y.xyw));
    // This is a hack for specular reflectance of 0
    bias *= saturate(SpecularColor.g * 50.0);
    return mad(SpecularColor, max(0, scale), max(0, bias));
}

// The guides' defaults, for a pixel with no surface.
void write_defaults(uint2 at, float hit_default)
{
    albedo_out[at] = float4(0.5, 0.5, 0.5, 1.0);
    specular_out[at] = float4(0.0, 0.0, 0.0, 1.0);
    normals_out[at] = float4(0.0, 0.0, 0.0, 0.0);
    if ((flags & (HAS_HIT | CLEAR_HIT)) != 0)
    {
        hit_out[at] = hit_default;
    }
}

float view_cosine(uint2 id, float3 n)
{
    float n_dot_v = nov;
    if (has_camera != 0)
    {
        float2 ndc = float2(((float)id.x + 0.5) / width * 2.0 - 1.0, 1.0 - ((float)id.y + 0.5) / height * 2.0);
        float3 ray = normalize(ndc.x / scale_x * right + ndc.y / scale_y * up - back);
        n_dot_v = dot(n, -ray);
    }
    return n_dot_v;
}

// 049459e0c78e0d50 and 11276d0c8bbe180a unpack table 1 dword 72 as
// R | G << 8 | B << 16 (oct24 X bits 0..11, Y bits 12..23), A[5:0] / 63 for roughness.
// This entry uses t0..t2 for packed water, its reversed depth and the NGX scene depth.
// Never inherit the opaque hit distance through a newly visible water surface.
[numthreads(8, 8, 1)]
void water(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= width || id.y >= height) return;
    float4 surface = albedo_in[id.xy];
    float depth = normals_rough_in[id.xy].r;
    float scene = specular_in[id.xy].r;
    uint rough = (uint)round(surface.a * 255.0) & 63u;
    if (!any(surface.rgb) || rough == 0 || !isfinite(depth) || !isfinite(scene)
        || !(depth > 0 && depth <= 1 && scene >= 0 && scene <= depth)) return;
    float3 n = oct24(surface.rgb);
    float roughness = (float)rough / 63.0;
    float n_dot_v = view_cosine(id.xy, n);
    albedo_out[id.xy] = float4(0, 0, 0, 1);
    specular_out[id.xy] = float4(EnvBRDFApprox2(float3(0.02, 0.02, 0.02), roughness * roughness, n_dot_v), 1);
    normals_out[id.xy] = float4(n, roughness);
    if ((flags & HAS_HIT) != 0) hit_out[id.xy] = 0;
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= width || id.y >= height)
    {
        return;
    }
    // Ahead of every read: the views of the targets are null then.
    if ((flags & CLEAR_ONLY) != 0)
    {
        write_defaults(id.xy, 0.0);
        return;
    }
    int3 at = int3(id.xy, 0);
    float4 albedo = albedo_in.Load(at);
    float4 normal_texel = normals_rough_in.Load(at);
    float4 specular = specular_in.Load(at);
    // Sky, or a pixel the pass never wrote. Check only payload channels:
    // albedo.a holds mat_id/flags, normal_texel.r holds gloss, and
    // normal_texel.gba holds the 24-bit octahedral normal.
    if (!any(normal_texel.gba) && !any(albedo.rgb) && !any(specular.rgb))
    {
        write_defaults(id.xy, (flags & HAS_HIT) != 0 ? FAR_HIT : 0.0);
        return;
    }
    float3 n = oct24(normal_texel.gba);
    float roughness = 1.0 - normal_texel.r;
    float n_dot_v = view_cosine(id.xy, n);
    float3 x2 = specular.rgb * specular.rgb;
    float3 f0 = x2 * (2.0 - x2);
    albedo_out[id.xy] = float4((flags & DECODE_SRGB) != 0 ? srgb_to_linear(albedo.rgb) : albedo.rgb, 1.0);
    specular_out[id.xy] = float4(EnvBRDFApprox2(f0, roughness * roughness, n_dot_v), 1.0);
    normals_out[id.xy] = float4(n, roughness);
    if ((flags & HAS_HIT) != 0)
    {
        hit_out[id.xy] = read_hit_distance(id.xy, n);
    }
    else if ((flags & CLEAR_HIT) != 0)
    {
        hit_out[id.xy] = 0.0;
    }
}
"#;

/// Pixels to a group along each side (the shader's `numthreads`).
const GROUP: u32 = 8;

/// The guides, in the order of the shader's writes (u0, u1, u2) and of
/// their names.
const GUIDES: [&str; 3] = ["Diffuse Albedo", "Specular Albedo", "Normals Roughness"];
/// The guides' format and its bytes a pixel.
const GUIDE_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
const GUIDE_BYTES: u64 = 8;
/// Specular hit-distance guide format (R16F, matching 65504.0 far sentinel).
const HIT_LABEL: &str = "Specular Hit Distance";
const HIT_FORMAT: DXGI_FORMAT = DXGI_FORMAT_R16_FLOAT;
const HIT_BYTES: u64 = 2;

/// Views a pass writes: five SRVs (`t0..t4`), then four UAVs (`u0..u3`).
const TOTAL_SRVS: usize = READS + 2;
const TOTAL_UAVS: usize = 4;
const VIEWS: usize = TOTAL_SRVS + TOTAL_UAVS;
/// Slots of views in the ring: passes whose lists may be in flight at once.
const RING: usize = 8;

/// The cosine between the normal and the view where the camera is not
/// known: looking straight at the surface.
const NOV_WITHOUT_CAMERA: f32 = 1.0;

/// The shader's `flags`. The albedo read is still sRGB-encoded: decode it.
const DECODE_SRGB: u32 = 1;
/// The shader's `flags`. Write the guides' defaults and read nothing.
const CLEAR_ONLY: u32 = 2;
/// The shader's `flags`. Valid reflection hit-distance tile bound at `t3`/`t4`.
const HAS_HIT: u32 = 4;
/// The shader's `flags`. Reflection hit-distance tile is half render size.
const HALF_HIT: u32 = 8;
/// The shader's `flags`. Clear `u3` (`hit_out`) to `0.0` without sampling `t3`/`t4`.
const CLEAR_HIT: u32 = 16;

/// The shader's constants (`cbuffer Constants`), in its packing: each
/// `float3` starts a 16-byte register and the scalar after it fills it.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
struct Constants {
    width: u32,
    height: u32,
    nov: f32,
    has_camera: u32,
    right: [f32; 3],
    scale_x: f32,
    up: [f32; 3],
    scale_y: f32,
    back: [f32; 3],
    flags: u32,
}

/// The constants' 32-bit values.
const CONSTANTS: u32 = (size_of::<Constants>() / 4) as u32;
const _: () = assert!(CONSTANTS == 16);
const _: () = assert!(std::mem::offset_of!(Constants, right) == 16);
const _: () = assert!(std::mem::offset_of!(Constants, scale_x) == 28);
const _: () = assert!(std::mem::offset_of!(Constants, up) == 32);
const _: () = assert!(std::mem::offset_of!(Constants, scale_y) == 44);
const _: () = assert!(std::mem::offset_of!(Constants, back) == 48);
const _: () = assert!(std::mem::offset_of!(Constants, flags) == 60);

/// The camera of the frame, for each pixel's view ray: its right, up and
/// back axes in world space and the projection's scale of x and y.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Camera {
    pub(super) right: [f32; 3],
    pub(super) up: [f32; 3],
    pub(super) back: [f32; 3],
    pub(super) scale: [f32; 2],
}

impl Camera {
    /// The camera of the upscaler's dispatch.
    pub(super) fn of(view: &crate::dlssfg::DispatchView) -> Camera {
        Camera {
            right: view.right,
            up: view.up,
            back: view.back,
            scale: view.scale,
        }
    }
}

/// The constants for a pass over `render` pixels, with the camera if it is
/// known, whose albedo is read sRGB-encoded (`decode_srgb`) or linear.
fn constants(render: [u32; 2], camera: Option<Camera>, decode_srgb: bool) -> Constants {
    let c = camera.unwrap_or(Camera {
        right: [0.0; 3],
        up: [0.0; 3],
        back: [0.0; 3],
        scale: [1.0; 2],
    });
    Constants {
        width: render[0],
        height: render[1],
        nov: NOV_WITHOUT_CAMERA,
        has_camera: u32::from(camera.is_some()),
        right: c.right,
        scale_x: c.scale[0],
        up: c.up,
        scale_y: c.scale[1],
        back: c.back,
        flags: if decode_srgb { DECODE_SRGB } else { 0 },
    }
}

/// The constants for a pass over `render` pixels that writes the guides'
/// defaults.
fn clear_constants(render: [u32; 2]) -> Constants {
    Constants {
        flags: CLEAR_ONLY,
        ..constants(render, None, false)
    }
}

/// The title's targets a pass reads.
const READS: usize = super::gbuffer::READ;

/// Optional owned reflection hit-distance and ownership-map snapshot textures
/// read alongside the G-buffer. Both rest in `NON_PIXEL_SHADER_RESOURCE` and
/// require no title-layout brackets.
#[derive(Clone)]
pub(super) struct HitRead {
    pub(super) distance: ID3D12Resource,
    pub(super) distance_view: D3D12_SHADER_RESOURCE_VIEW_DESC,
    pub(super) owners: ID3D12Resource,
    pub(super) owners_view: D3D12_SHADER_RESOURCE_VIEW_DESC,
    pub(super) half_res: bool,
}

/// The title's targets of one pass (albedo, normals with gloss, specular) as
/// the conversion reads them, plus optional reflection hit-distance input.
#[derive(Clone)]
pub(super) struct Reads {
    pub(super) textures: [Arc<HostTexture>; READS],
    /// The view each is read through ([`read_view`]).
    pub(super) views: [D3D12_SHADER_RESOURCE_VIEW_DESC; READS],
    /// The albedo's view gives its sRGB-encoded values as they are: the
    /// conversion decodes them.
    pub(super) decode_srgb: bool,
    /// Optional hit-distance and ownership textures bound at `t3` / `t4`.
    pub(super) hit: Option<HitRead>,
}

/// The barriers ahead of and behind the pass for the host textures it reads
/// that are in a layout no compute shader reads, each texture once: two of
/// the title's targets may stand for one.
const MAX_READS: usize = READS;

#[derive(Default)]
pub(super) struct Brackets([Option<(usize, [Texture; 2])>; MAX_READS]);

impl Brackets {
    /// The barriers that take `texture` from `layout` to the read and back.
    pub(super) fn add(&mut self, texture: &HostTexture, layout: u32) -> Result<(), Fallback> {
        let pair =
            crate::barriers::bracket_compute_read(texture, layout).ok_or(Fallback::Layout)?;
        self.add_pair(texture.texture.as_raw() as usize, pair)
    }

    /// The barriers `pair` for the host texture at `host`, unless it has its
    /// own already: a second transition would name a layout it left.
    fn add_pair(&mut self, host: usize, pair: [Texture; 2]) -> Result<(), Fallback> {
        if self.0.iter().flatten().any(|&(h, _)| h == host) {
            return Ok(());
        }
        let free = self
            .0
            .iter_mut()
            .find(|slot| slot.is_none())
            .ok_or(Fallback::Layout)?;
        *free = Some((host, pair));
        Ok(())
    }

    /// Those ahead of the pass (0) or behind it (1).
    fn side(&self, side: usize) -> impl Iterator<Item = Texture> + '_ {
        self.0.iter().flatten().map(move |(_, pair)| pair[side])
    }
}

/// What a pass converts ([`record`], [`ahead`]).
pub(super) struct Pass<'a> {
    pub(super) hit_room: Option<u64>,
    pub(super) render: [u32; 2],
    /// The frame it is recorded in, for how long a failed making of the
    /// guides is not tried again.
    pub(super) frame: u64,
    pub(super) reads: &'a Reads,
    /// The dispatch's camera, if it is known.
    pub(super) camera: Option<Camera>,
}

/// The texels' bytes of the three guides for `width` x `height` pixels: None
/// for an empty size, one past the host's largest 2D texture, or one whose
/// bytes overflow.
fn guide_bytes([width, height]: [u32; 2]) -> Option<u64> {
    let side = 1..=D3D12_REQ_TEXTURE2D_U_OR_V_DIMENSION;
    if !side.contains(&width) || !side.contains(&height) {
        return None;
    }
    let pixels = u64::from(width).checked_mul(u64::from(height))?;
    pixels.checked_mul(GUIDE_BYTES)?.checked_mul(GUIDES.len() as u64)
}

fn placed_bytes(each: u64, texels: u64, count: u64) -> u64 {
    let size = if each == 0 || each == u64::MAX {
        let align = u64::from(D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT);
        (texels / count).div_ceil(align).saturating_mul(align)
    } else {
        each
    };
    size.saturating_mul(count)
}

fn hit_fits(room: Option<u64>, bytes: u64) -> bool {
    room.is_none_or(|free| free >= ROOM_TO_MAKE.saturating_add(bytes))
}

/// Water is optional. Only allocate while the mandatory guides are resident,
/// leaving their creation reserve intact even if the cached sample is old.
pub(super) fn water_fits(device: &ID3D12Device, size: [u32; 2], frame: u64) -> bool {
    let Some(room) = crate::cardmem::room().1 else { return false };
    // (Where the frame's conversion will be recorded is not known yet: the
    // write that more lists keep from the guides.)
    if !kept().ready(size, frame, Use::ConvertOrClear) || guide_bytes(size).is_none() {
        return false;
    }
    let bytes = [super::water::SURFACE, super::water::DEPTH].map(|format| {
        let desc = D3D12_RESOURCE_DESC { Format: format, ..guide_desc(size) };
        // SAFETY: size validated above, live device, one complete texture description.
        unsafe { device.GetResourceAllocationInfo(0, &[desc]) }.SizeInBytes
    });
    water_budget(room, bytes)
}

fn water_budget(room: u64, [surface, depth]: [u64; 2]) -> bool {
    surface != 0 && depth != 0 && surface.checked_add(depth)
        .and_then(|bytes| bytes.checked_add(ROOM_TO_MAKE))
        .is_some_and(|need| room >= need)
}

/// Hit-distance guide description of `render` pixels (`R16_FLOAT`).
fn hit_desc([width, height]: [u32; 2]) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Format: HIT_FORMAT,
        ..guide_desc([width, height])
    }
}

/// One guide of `render` pixels.
fn guide_desc([width, height]: [u32; 2]) -> D3D12_RESOURCE_DESC {
    D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: GUIDE_FORMAT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    }
}

/// With less than this free on the card besides the guides, the run's first
/// ones are not made: what the title streams in the next seconds goes first.
/// Asked of the first ones alone ([`GuidesState::had`]).
const ROOM_TO_MAKE: u64 = 512 << 20;
/// With less than this free the guides go that no frame uses
/// ([`check_pressure`]).
const ROOM_TO_KEEP: u64 = 256 << 20;
/// Frames in a row without ray reconstruction after which the guides count
/// as not used: a menu or a load, not a lone frame that went without.
const UNUSED_AFTER: u32 = 120;
/// Frames until guides that could not be made are tried again.
const RETRY_AFTER: u64 = 120;

pub(super) fn under_pressure(headroom: Option<u64>) -> bool {
    headroom.is_some_and(|room| room < ROOM_TO_KEEP)
}

/// The guides (`T`) of a render size, as far as there are any.
enum GuideSlot<T> {
    Empty,
    /// One caller makes them now, with no lock held; `bytes`: what they take.
    Allocating {
        size: [u32; 2],
        bytes: u64,
    },
    Ready {
        size: [u32; 2],
        textures: T,
        /// The frame of the conversion submitted last into them
        /// ([`GuidesState::converted`]): what they hold behind every list
        /// submitted so far. None: nothing yet, or their defaults.
        converted: Option<u64>,
    },
    /// Their making failed in frame `at`; `low`: the card had no room for
    /// them since.
    Failed {
        size: [u32; 2],
        at: u64,
        low: bool,
    },
}

/// The guides kept, and how often they were let go. Guides made while they
/// were let go are not kept: who makes them reads `generation` before and
/// finds another one behind ([`GuidesState::begin`], [`GuidesState::finish`]).
///
/// What a method gives back holds textures, whose last release is a host
/// call: the caller drops it once it has left the state's lock.
struct GuidesState<T> {
    /// Guides were made in this run. The card's room is asked for the first
    /// ones only: the layer fills the card up to its target
    /// (`crate::cardmem`), so on a card the title's world fills the room for
    /// others never comes back, and ray reconstruction would stay off for the
    /// rest of the run. Nor would it be a gain: without guides super
    /// resolution's feature is made beside ray reconstruction's.
    had: bool,
    generation: u64,
    last_request: Option<u64>,
    slot: GuideSlot<T>,
    /// No conversion noted for a frame before this one may stand in: set at a
    /// camera cut (its frame) and at the title's frame reset (every frame so
    /// far), so a frame after either never takes guides of a view before it,
    /// even from a conversion of an earlier frame recorded after the cut.
    stand_in_from: u64,
    /// The lists recorded to write or read the guides kept, and not
    /// submitted yet: which of them runs first is not known. Those of a set
    /// let go are gone with it: none is recorded into it any more.
    waiting: Vec<Waiting>,
}

/// A list's use of the guides kept, in [`GuidesState::waiting`].
struct Waiting {
    over: Arc<AtomicBool>,
    frame: u64,
    as_: Use,
}

/// What a list does with the guides kept once it runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Use {
    /// Reads those of a frame next to its own.
    Read,
    /// Writes its frame's conversion, whose G-buffer the list itself has.
    Convert,
    /// Writes its frame's conversion, or the guides' defaults if there is no
    /// G-buffer to read by the time it is submitted ([`ahead`]).
    ConvertOrClear,
}

/// A list's hold on what the guides contain, from its recording to its
/// submission ([`Claim::submitted`]) or until the recording goes (dropped).
///
/// The guides are one set of textures, so a read finds what the last write
/// submitted ahead of it left, not what they held at its recording. A read
/// and a write that both wait are therefore of frames that may stand in for
/// each other ([`GuidesState::together`]), whichever is submitted first, and
/// never beside a write that may turn out to be of the defaults
/// ([`Use::ConvertOrClear`]).
pub(super) struct Claim(Arc<AtomicBool>);

impl Claim {
    /// Its list goes to the card: the order is known from here on.
    pub(super) fn submitted(&self) {
        self.0.store(true, Release);
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.submitted();
    }
}

/// What [`GuidesState::begin`] found.
enum Begun<T> {
    /// The guides there are.
    Kept(T),
    /// None: the caller makes them, for `generation`, and says how it went
    /// ([`GuidesState::finish`]). `old`: what they take the place of.
    Make { generation: u64, old: GuideSlot<T> },
}

impl<T: Clone> GuidesState<T> {
    const fn new() -> Self {
        GuidesState {
            had: false,
            generation: 0,
            last_request: None,
            slot: GuideSlot::Empty,
            stand_in_from: 0,
            waiting: Vec::new(),
        }
    }

    /// Whether the guides of either frame may stand in for the other's: near
    /// each other, with no known cut between them.
    fn together(&self, a: u64, b: u64) -> bool {
        a.abs_diff(b) <= super::FRESH_FRAMES
            && (a < self.stand_in_from) == (b < self.stand_in_from)
    }

    /// Whether a list that waits keeps one of `frame` from using the guides
    /// `as_`: one of them reads what the other writes, and that may be the
    /// defaults, or of a frame that may not stand in for the reader's.
    fn blocked(&self, frame: u64, as_: Use) -> bool {
        self.waiting.iter().any(|w| {
            (w.as_ == Use::Read) != (as_ == Use::Read)
                && !w.over.load(Acquire)
                && (w.as_ == Use::ConvertOrClear
                    || as_ == Use::ConvertOrClear
                    || !self.together(w.frame, frame))
        })
    }

    /// The list's recording frame governs history; the current title frame governs idle age.
    fn observe_request(&mut self, recorded: u64, observed: u64) {
        self.note_request(recorded.max(observed));
    }

    fn note_request(&mut self, frame: u64) {
        self.last_request = Some(self.last_request.map_or(frame, |last| last.max(frame)));
    }

    fn claim(&mut self, frame: u64, as_: Use) -> Claim {
        self.note_request(frame);
        self.waiting.retain(|w| !w.over.load(Acquire));
        let over = Arc::new(AtomicBool::new(false));
        self.waiting.push(Waiting { over: Arc::clone(&over), frame, as_ });
        Claim(over)
    }

    /// The right to write `frame`'s conversion into `textures`, `as_` one of
    /// the two writes. None if they are not those kept any more (`same`), or a
    /// list that waits to read them could find the defaults, or a frame that
    /// may not stand in for its own.
    fn claim_write(&mut self, textures: &T, frame: u64, as_: Use, same: fn(&T, &T) -> bool) -> Option<Claim> {
        let kept = matches!(&self.slot, GuideSlot::Ready { textures: kept, .. } if same(kept, textures));
        (kept && !self.blocked(frame, as_)).then(|| self.claim(frame, as_))
    }

    /// [`Self::converted_near`] for a list to read once it runs. None too if
    /// a conversion that waits for its submission may not stand in for
    /// `frame`, or may write the defaults: it could be submitted first.
    fn stand_in(&mut self, render: [u32; 2], frame: u64) -> Option<(T, Claim)> {
        let textures = self.converted_near(render, frame)?;
        (!self.blocked(frame, Use::Read)).then(|| (textures, self.claim(frame, Use::Read)))
    }

    /// Lets go of what there is and of what is being made.
    fn release(&mut self) -> GuideSlot<T> {
        self.waiting.clear();
        self.last_request = None;
        self.generation = self.generation.wrapping_add(1);
        std::mem::replace(&mut self.slot, GuideSlot::Empty)
    }

    /// Only a long-unused Ready set with no unsubmitted claim or outside owner.
    /// A submitted list retains its resource references independently.
    fn take_idle(&mut self, frame: u64, exclusive: impl FnOnce(&T) -> bool) -> Option<GuideSlot<T>> {
        let old_enough = self.last_request.and_then(|last| frame.checked_sub(last))
            .is_some_and(|age| age >= u64::from(UNUSED_AFTER));
        if !old_enough || self.waiting.iter().any(|w| !w.over.load(Acquire)) {
            return None;
        }
        match &self.slot {
            GuideSlot::Ready { textures, .. } if exclusive(textures) => Some(self.release()),
            _ => None,
        }
    }

    /// Whether `frame`'s conversion can go into the guides there are, `as_`.
    fn ready(&self, render: [u32; 2], frame: u64, as_: Use) -> bool {
        matches!(&self.slot, GuideSlot::Ready { size, .. } if *size == render) && !self.blocked(frame, as_)
    }

    /// Whether a pass of `frame` at `render` pixels has guides here or may
    /// make them, where they take `bytes` and `headroom` bytes of the card
    /// are free (`None`: not known, which is no sign of a full card). Guides
    /// of another size are let go, and so are the run's first ones when the
    /// card runs out of room while they are made.
    ///
    /// Refused for want of room ([`Fallback::Budget`]), it is asked anew at
    /// the next frame. A making that failed is tried again after
    /// [`RETRY_AFTER`] frames, once the card has room after it had none, or
    /// at another size. One that is under way is another caller's.
    ///
    /// Guides that a waiting read keeps `frame`'s conversion out of
    /// ([`Self::claim_write`]) are left to that read and others made, or kept
    /// where the card has no room for more. That is asked of the card whether
    /// or not there were guides before ([`Self::had`]): the read's stay beside
    /// the new ones until it ran, and the next frame has them again.
    fn admitted(
        &mut self,
        render: [u32; 2],
        bytes: u64,
        headroom: Option<u64>,
        frame: u64,
        as_: Use,
    ) -> (Result<(), Fallback>, GuideSlot<T>) {
        let spare = headroom.is_none_or(|room| room >= bytes.saturating_add(ROOM_TO_MAKE));
        let room = self.had || spare;
        let blocked = self.blocked(frame, as_);
        self.note_request(frame);
        match &mut self.slot {
            GuideSlot::Ready { size, .. } if *size == render => {
                if !blocked {
                    (Ok(()), GuideSlot::Empty)
                } else if spare {
                    (Ok(()), std::mem::replace(&mut self.slot, GuideSlot::Empty))
                } else {
                    (Err(Fallback::Budget), GuideSlot::Empty)
                }
            }
            // What they take may not be off the card's free bytes yet.
            GuideSlot::Allocating { bytes, .. } => {
                if !self.had
                    && headroom.is_some_and(|room| room < bytes.saturating_add(ROOM_TO_KEEP))
                {
                    (Err(Fallback::Budget), self.release())
                } else {
                    (Err(Fallback::Conversion), GuideSlot::Empty)
                }
            }
            GuideSlot::Failed { size, at, low } if *size == render => {
                *low |= !room;
                if !room {
                    (Err(Fallback::Budget), GuideSlot::Empty)
                } else if *low || frame.abs_diff(*at) >= RETRY_AFTER {
                    (Ok(()), std::mem::replace(&mut self.slot, GuideSlot::Empty))
                } else {
                    (Err(Fallback::Conversion), GuideSlot::Empty)
                }
            }
            // Those of another size are of no more use either way.
            _ if room => (Ok(()), std::mem::replace(&mut self.slot, GuideSlot::Empty)),
            _ => (Err(Fallback::Budget), self.release()),
        }
    }

    /// A pass at `render` pixels that was let through asks for its guides:
    /// those there are, or word to make them, which take `bytes`. `active`:
    /// ray reconstruction runs, read under the state's lock.
    fn begin(&mut self, active: bool, render: [u32; 2], bytes: u64) -> Result<Begun<T>, Fallback> {
        if !active {
            return Err(Fallback::Stopped);
        }
        match &self.slot {
            GuideSlot::Ready { size, textures, .. } if *size == render => {
                Ok(Begun::Kept(textures.clone()))
            }
            GuideSlot::Allocating { .. } => Err(Fallback::Conversion),
            _ => Ok(Begun::Make {
                generation: self.generation,
                old: std::mem::replace(
                    &mut self.slot,
                    GuideSlot::Allocating {
                        size: render,
                        bytes,
                    },
                ),
            }),
        }
    }

    /// The caller told to make guides ([`Begun::Make`]) made them (`made`),
    /// or could not: they are kept, or that it failed, unless they were let
    /// go or turned off meanwhile. The caller has them back then to drop, in
    /// the answer's other half.
    fn finish(
        &mut self,
        active: bool,
        generation: u64,
        render: [u32; 2],
        frame: u64,
        made: Option<T>,
    ) -> (Result<T, Fallback>, Option<T>) {
        let reserved = self.generation == generation
            && matches!(self.slot, GuideSlot::Allocating { size, .. } if size == render);
        if !reserved {
            return (Err(Fallback::Stopped), made);
        }
        if !active {
            self.slot = GuideSlot::Empty;
            return (Err(Fallback::Stopped), made);
        }
        match made {
            Some(textures) => {
                self.waiting.clear();
                self.had = true;
                self.note_request(frame);
                self.slot = GuideSlot::Ready {
                    size: render,
                    textures: textures.clone(),
                    converted: None,
                };
                (Ok(textures), None)
            }
            None => {
                self.slot = GuideSlot::Failed {
                    size: render,
                    at: frame,
                    low: false,
                };
                (Err(Fallback::Conversion), None)
            }
        }
    }

    /// A list that writes `textures` was submitted, with the conversion of
    /// `frame`'s G-buffer or (`None`) the guides' defaults: noted on the
    /// guides kept if they are those (`same`), in the order of the
    /// submissions, as the last write is what they hold. Nothing of before a
    /// cut ([`Self::cut`]) stands in, so its frame is not kept.
    fn converted(&mut self, textures: &T, frame: Option<u64>, same: fn(&T, &T) -> bool) {
        let from = self.stand_in_from;
        if let GuideSlot::Ready {
            textures: kept,
            converted,
            ..
        } = &mut self.slot
            && same(kept, textures)
        {
            *converted = frame.filter(|&at| at >= from);
        }
    }

    /// What was converted for a frame before `from` shows a view before a
    /// camera cut or the title's frame reset: none of it stands in from here
    /// on ([`Self::converted_near`]), nor does a conversion noted for such a
    /// frame later ([`Self::converted`]). Never moves back.
    fn cut(&mut self, from: u64) {
        self.stand_in_from = self.stand_in_from.max(from);
        if let GuideSlot::Ready { converted, .. } = &mut self.slot
            && converted.is_some_and(|at| at < self.stand_in_from)
        {
            *converted = None;
        }
    }

    /// The guides kept at `render` pixels, where the conversion submitted
    /// last into them was for a frame within [`super::FRESH_FRAMES`] of `frame`
    /// and on the same side of the most recent camera cut: those of a frame next to it,
    /// for a frame that has no conversion of its own.
    fn converted_near(&self, render: [u32; 2], frame: u64) -> Option<T> {
        match &self.slot {
            GuideSlot::Ready {
                size,
                textures,
                converted: Some(at),
            } if *size == render && self.together(*at, frame) => {
                Some(textures.clone())
            }
            _ => None,
        }
    }
}

/// The three mandatory guides for one render size together with an immutable
/// 9-descriptor shader-visible heap (five null SRVs + three color UAVs + one
/// null `u3` UAV) populated once at creation. `CLEAR_ONLY` binds this heap
/// directly without acquiring any slot of the shared conversion ring. The
/// optional `R16_FLOAT` hit-distance guide is allocated lazily only when a
/// frame actually supplies a reflection tile.
struct GuideSet {
    clear_heap: ID3D12DescriptorHeap,
    clear_gpu: u64,
    textures: [ID3D12Resource; 3],
    hit_distance: Mutex<Option<ID3D12Resource>>,
}

impl GuideSet {
    /// Returns the lazily allocated `R16_FLOAT` hit-distance guide, creating
    /// it on first use. A creation failure returns `None` without failing the
    /// mandatory three guides or dropping back to Super Resolution.
    fn ensure_hit_distance(&self, device: &ID3D12Device, render: [u32; 2], room: Option<u64>) -> Option<ID3D12Resource> {
        let [width, height] = render;
        ensure_hit_with(
            &self.hit_distance,
            render,
            room,
            || {
                // SAFETY: size query on the live device with one valid description.
                unsafe { device.GetResourceAllocationInfo(0, &[hit_desc(render)]) }.SizeInBytes
            },
            || {
                let heap = D3D12_HEAP_PROPERTIES {
                    Type: D3D12_HEAP_TYPE_DEFAULT,
                    ..Default::default()
                };
                let mut hit_texture: Option<ID3D12Resource> = None;
                let h_desc = hit_desc(render);
                // SAFETY: plain creation of an R16_FLOAT UAV texture in COMMON layout.
                let hit_result = unsafe {
                    device.CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &h_desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut hit_texture,
                    )
                };
                let created = match (hit_result, hit_texture) {
                    (Ok(()), Some(t)) => t,
                    (result, _) => {
                        static SAID: AtomicBool = AtomicBool::new(false);
                        if !SAID.swap(true, Relaxed) {
                            tracing::warn!(
                                guide = HIT_LABEL,
                                width,
                                height,
                                "ray reconstruction: optional hit guide could not be made, binding null: {result:?} (said once)"
                            );
                        }
                        return None;
                    }
                };
                crate::hostmem::committed(crate::hostmem::Pool::RayReconstruction, &heap, &created);
                crate::residency::set_resource(device, &created, crate::residency::Priority::Critical);
                crate::host::name(&created, || {
                    format!("Ray Reconstruction {HIT_LABEL} {width}x{height}")
                });
                Some(created)
            },
        )
    }
}

/// Shared budget-checked lazy allocation for the optional hit-distance guide.
fn ensure_hit_with<R: Clone>(
    slot: &Mutex<Option<R>>,
    render: [u32; 2],
    room: Option<u64>,
    hit_each: impl FnOnce() -> u64,
    create: impl FnOnce() -> Option<R>,
) -> Option<R> {
    {
        let guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(existing) = guard.as_ref() {
            return Some(existing.clone());
        }
    }
    let [width, height] = render;
    // A cached hit texture costs nothing extra. Only a new allocation
    // has to fit after reserving the mandatory guides.
    if room.is_some() {
        let each = hit_each();
        let bytes = u64::from(width) * u64::from(height) * HIT_BYTES;
        if !hit_fits(room, placed_bytes(each, bytes, 1)) {
            return None;
        }
    }
    let created = create()?;
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = guard.as_ref() {
        return Some(existing.clone());
    }
    *guard = Some(created.clone());
    Some(created)
}

static GUIDES_KEPT: Mutex<GuidesState<Arc<GuideSet>>> = Mutex::new(GuidesState::new());

fn kept() -> std::sync::MutexGuard<'static, GuidesState<Arc<GuideSet>>> {
    GUIDES_KEPT.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the pass records with, made once.
struct Made {
    root: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
    heap: ID3D12DescriptorHeap,
    cpu: usize,
    gpu: u64,
    step: u32,
    ring: Mutex<RingState<RING>>,
}

// SAFETY: D3D12 objects are free-threaded; the rest is behind its locks.
unsafe impl Send for Made {}
// SAFETY: as above.
unsafe impl Sync for Made {}

/// A slot of the ring's views, taken until this is dropped.
pub(crate) struct Slot {
    index: usize,
    _token: Arc<()>,
}

static MADE: OnceLock<Result<Made, String>> = OnceLock::new();

fn made(device: &ID3D12Device) -> Result<&'static Made, Fallback> {
    let made = MADE.get_or_init(|| {
        let made = Made::new(device, windows::core::s!("main"));
        if let Err(e) = &made {
            tracing::warn!(
                "ray reconstruction: its guides' pass could not be made, so frames go without it this run: {e} (said once)"
            );
        }
        made
    });
    made.as_ref().map_err(|_| Fallback::Conversion)
}

impl Made {
    fn new(device: &ID3D12Device, entry: windows::core::PCSTR) -> Result<Made, String> {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let range = |kind, count, base, at| D3D12_DESCRIPTOR_RANGE {
            RangeType: kind,
            NumDescriptors: count,
            BaseShaderRegister: base,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: at,
        };
        // t0-t4 (5 SRVs), then u0-u3 (4 UAVs).
        let ranges = [
            range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, TOTAL_SRVS as u32, 0, 0),
            range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, TOTAL_UAVS as u32, 0, TOTAL_SRVS as u32),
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
        let desc = D3D12_ROOT_SIGNATURE_DESC {
            NumParameters: params.len() as u32,
            pParameters: params.as_ptr(),
            NumStaticSamplers: 0,
            pStaticSamplers: std::ptr::null(),
            Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
        };
        let code = crate::host::compile(
            SOURCE,
            entry,
            windows::core::s!("cs_5_1"),
        )
        .map_err(|e| format!("its shader did not compile ({e})"))?;
        // SAFETY: the description points at the live parameters and ranges;
        // the blob's bytes are used before it is dropped; the pipeline's
        // description points at the live code and root signature through
        // the call; plain heap creation and queries.
        unsafe {
            let mut blob: Option<windows::Win32::Graphics::Direct3D::ID3DBlob> = None;
            D3D12SerializeRootSignature(&desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, None)
                .map_err(|e| format!("its root signature ({e})"))?;
            let blob = blob.ok_or("its root signature (no blob)")?;
            let bytes = std::slice::from_raw_parts(
                blob.GetBufferPointer().cast::<u8>(),
                blob.GetBufferSize(),
            );
            let root: ID3D12RootSignature = device
                .CreateRootSignature(0, bytes)
                .map_err(|e| format!("its root signature ({e})"))?;
            let pipeline: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE {
                        pShaderBytecode: code.as_ptr().cast(),
                        BytecodeLength: code.len(),
                    },
                    ..Default::default()
                })
                .map_err(|e| format!("its pipeline ({e})"))?;
            let heap: ID3D12DescriptorHeap = device
                .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                    Type: kind,
                    NumDescriptors: (RING * VIEWS) as u32,
                    Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
                    NodeMask: 0,
                })
                .map_err(|e| format!("its descriptor heap ({e})"))?;
            crate::host::name(&heap, || "Ray Reconstruction guide views".to_owned());
            Ok(Made {
                cpu: heap.GetCPUDescriptorHandleForHeapStart().ptr,
                gpu: heap.GetGPUDescriptorHandleForHeapStart().ptr,
                step: device.GetDescriptorHandleIncrementSize(kind),
                heap,
                root,
                pipeline,
                ring: Mutex::new(RingState::new()),
            })
        }
    }
}

/// The guides for `render`: those kept if they have its size, else new ones,
/// for a pass [`admit`] let through, with the right to write `frame`'s
/// conversion into them. The old ones are let go first; a list
/// that used them keeps them alive until it has run (it was given them,
/// [`reserve`]).
fn guides(
    device: &ID3D12Device,
    render: [u32; 2],
    frame: u64,
    as_: Use,
) -> Result<(Arc<GuideSet>, Claim), Fallback> {
    let guides = guides_kept_or_made(device, render, frame)?;
    // Let go since, or a list came to wait for what they hold: this frame
    // goes without, as when they could not be made.
    let claim = {
        let mut state = kept();
        let claim = state.claim_write(&guides, frame, as_, Arc::ptr_eq);
        if claim.is_some() {
            state.observe_request(frame, crate::frame::current());
        }
        claim
    };
    Ok((guides, claim.ok_or(Fallback::Conversion)?))
}

fn guides_kept_or_made(
    device: &ID3D12Device,
    render: [u32; 2],
    frame: u64,
) -> Result<Arc<GuideSet>, Fallback> {
    let bytes = guide_bytes(render).ok_or(Fallback::Conversion)?;
    let begun = {
        let mut state = kept();
        let begun = state.begin(super::active(), render, bytes)?;
        state.observe_request(frame, crate::frame::current());
        begun
    };
    let (generation, old) = match begun {
        Begun::Kept(textures) => return Ok(textures),
        Begun::Make { generation, old } => (generation, old),
    };
    drop(old);
    // Made with no lock held: creation is a host call.
    let made = make_guides(device, render);
    let (guides, unwanted) = {
        let mut state = kept();
        let result = state.finish(super::active(), generation, render, frame, made);
        if result.0.is_ok() {
            state.observe_request(frame, crate::frame::current());
        }
        result
    };
    drop(unwanted);
    guides
}

/// Lets the guides go on a full card while no frame uses them, `without`
/// frames in a row having gone without ray reconstruction before this one:
/// asked at every frame, also one that cannot use guides. The guides in use
/// stay: a full card is the usual state of one the title's world fills
/// ([`GuidesState::had`]).
pub(super) fn check_pressure(headroom: Option<u64>, without: u32) {
    if without >= UNUSED_AFTER && under_pressure(headroom) {
        release_targets();
    }
}

fn idle_guide_pressure(budget: u64, used: u64, target: u64) -> bool {
    budget != 0 && used > target
}

/// Called only by the once-per-second host sweep, also when no RR dispatch occurs.
pub(super) fn reclaim_idle() {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if !*ENABLED.get_or_init(|| larp_core::switch::asked("LARP_RR_IDLE_GUIDES_TRIM") == Some(true))
        || !super::active()
    {
        return;
    }
    let Some(local) = crate::cardmem::last_figures() else { return };
    if !idle_guide_pressure(local.budget, local.used, local.target()) {
        return;
    }
    let old = {
        let Ok(mut state) = GUIDES_KEPT.try_lock() else { return };
        state.take_idle(crate::frame::current(), |textures| Arc::strong_count(textures) == 1)
    };
    if let Some(GuideSlot::Ready { size: [width, height], .. }) = &old {
        // The other half of the line that says they were made: together they show how often
        // a pause takes the guides, and what each time gives back.
        tracing::info!(
            size = format_args!("{width}x{height}"),
            mib = guide_bytes([*width, *height]).unwrap_or(0) >> 20,
            "ray reconstruction: idle guides let go, the card holds more than its target"
        );
    }
    drop(old);
}

/// Shared admission decision for the three mandatory guides, returning the
/// remaining headroom available for an optional hit-distance guide.
///
/// On a ready hit, the decision runs under a single lock acquisition. On a
/// miss, the mutex is dropped before invoking `guide_each` (which performs a
/// host `GetResourceAllocationInfo` call), then reacquired and rechecked so
/// concurrent residency avoids charging the three guides against headroom.
fn admit_guides_with<T: Clone>(
    state: &Mutex<GuidesState<T>>,
    render: [u32; 2],
    texels: u64,
    headroom: Option<u64>,
    frame: u64,
    as_: Use,
    observe: impl Fn() -> u64,
    guide_each: impl FnOnce() -> u64,
) -> (Result<Option<u64>, Fallback>, GuideSlot<T>) {
    {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        guard.observe_request(frame, observe());
        if guard.ready(render, frame, as_) {
            let (verdict, old) = guard.admitted(render, 0, headroom, frame, as_);
            return (verdict.map(|()| headroom), old);
        }
    }
    let queried = placed_bytes(guide_each(), texels, GUIDES.len() as u64);
    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
    guard.observe_request(frame, observe());
    let bytes = if guard.ready(render, frame, as_) { 0 } else { queried };
    let (verdict, old) = guard.admitted(render, bytes, headroom, frame, as_);
    (verdict.map(|()| headroom.map(|room| room.saturating_sub(bytes))), old)
}

/// Whether a pass of `frame` at `render` pixels can have its guides, with
/// `headroom` bytes of the card free if that is known: the pass itself is
/// made, and its guides are there or may be made
/// ([`GuidesState::admitted`]). Guides of another size are let go here.
/// Records nothing.
/// Returns the remaining headroom for an optional hit guide.
pub(super) fn admit(render: [u32; 2], headroom: Option<u64>, frame: u64, as_: Use) -> Result<Option<u64>, Fallback> {
    let texels = guide_bytes(render).ok_or(Fallback::Conversion)?;
    let host = crate::host::host().ok_or(Fallback::Conversion)?;
    made(&host.device)?;
    let (verdict, old) = admit_guides_with(&GUIDES_KEPT, render, texels, headroom, frame, as_, crate::frame::current, || {
        // SAFETY: size query on the live device with one valid description.
        unsafe { host.device.GetResourceAllocationInfo(0, &[guide_desc(render)]) }.SizeInBytes
    });
    drop(old);
    verdict
}

/// The UAV description shared by the three RGBA16F guide write descriptors.
fn guide_uav_desc() -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: GUIDE_FORMAT,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV {
                MipSlice: 0,
                PlaneSlice: 0,
            },
        },
    }
}

/// The UAV description for the `R16_FLOAT` specular hit-distance guide (`u3`).
fn hit_uav_desc() -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: HIT_FORMAT,
        ..guide_uav_desc()
    }
}

/// Three guides of `render` pixels in the common layout plus their immutable
/// `CLEAR_ONLY` descriptor heap, or None (said once).
fn make_guides(device: &ID3D12Device, render: [u32; 2]) -> Option<Arc<GuideSet>> {
    let [width, height] = render;
    let desc = guide_desc(render);
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut made = Vec::with_capacity(GUIDES.len());
    for label in GUIDES {
        let mut texture: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a texture; the common state is the
        // common layout.
        let result = unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COMMON,
                None,
                &mut texture,
            )
        };
        let texture = match (result, texture) {
            (Ok(()), Some(t)) => t,
            (result, _) => {
                static SAID: AtomicBool = AtomicBool::new(false);
                if !SAID.swap(true, Relaxed) {
                    tracing::warn!(
                        guide = label,
                        width,
                        height,
                        "ray reconstruction: a guide could not be made, tried again in {RETRY_AFTER} frames: \
                         {result:?} (said once)"
                    );
                }
                return None;
            }
        };
        crate::hostmem::committed(crate::hostmem::Pool::RayReconstruction, &heap, &texture);
        crate::residency::set_resource(device, &texture, crate::residency::Priority::Critical);
        crate::host::name(&texture, || {
            format!("Ray Reconstruction {label} {width}x{height}")
        });
        made.push(texture);
    }
    let textures: [ID3D12Resource; 3] = made.try_into().ok()?;
    let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
    // SAFETY: plain shader-visible descriptor heap creation on a live device.
    let clear_heap: ID3D12DescriptorHeap = match unsafe {
        device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: kind,
            NumDescriptors: VIEWS as u32,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE,
            NodeMask: 0,
        })
    } {
        Ok(heap) => heap,
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    width,
                    height,
                    "ray reconstruction: clear descriptor heap could not be made, tried again in {RETRY_AFTER} frames: \
                     {e:?} (said once)"
                );
            }
            return None;
        }
    };
    crate::host::name(&clear_heap, || {
        format!("Ray Reconstruction clear views {width}x{height}")
    });
    let write = guide_uav_desc();
    let hit_write = hit_uav_desc();
    let null = null_view();
    // SAFETY: `clear_heap` is newly created and not yet bound on any command
    // list; `textures` are live 2D UAV-capable resources kept co-owned inside
    // `GuideSet` for the full lifetime of `clear_heap`; null SRV/UAV views
    // specify explicit formats and 2D dimensions.
    let clear_gpu = unsafe {
        let base = clear_heap.GetCPUDescriptorHandleForHeapStart().ptr;
        let step = device.GetDescriptorHandleIncrementSize(kind) as usize;
        for i in 0..TOTAL_SRVS {
            let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + i * step };
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null), at);
        }
        for (i, guide) in textures.iter().enumerate() {
            let at = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: base + (TOTAL_SRVS + i) * step,
            };
            device.CreateUnorderedAccessView(guide, None::<&ID3D12Resource>, Some(&write), at);
        }
        let hit_at = D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: base + (TOTAL_SRVS + 3) * step,
        };
        device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&hit_write), hit_at);
        clear_heap.GetGPUDescriptorHandleForHeapStart().ptr
    };
    tracing::info!(
        size = format_args!("{width}x{height}"),
        mib = guide_bytes(render).unwrap_or(0) >> 20,
        "ray reconstruction: guides made for the render size"
    );
    Some(Arc::new(GuideSet {
        clear_heap,
        clear_gpu,
        textures,
        hit_distance: Mutex::new(None),
    }))
}

/// The guides that hold the conversion of a frame within
/// [`super::FRESH_FRAMES`] of `frame` behind every list submitted so far
/// ([`Conversion`]), at `render` pixels, for a dispatch of `frame`
/// in `list` that has no conversion of its own: `list` keeps them until it
/// has run. None where there are no such guides.
///
/// When `list` runs they hold what the last conversion ahead of it on the
/// graphics queue wrote. That may be one submitted after this recording: the
/// [`Claim`], which `list` holds until its submission, keeps it to a frame
/// next to `frame`. So they hold a frame next to `frame`'s G-buffer, or the guides'
/// defaults where a conversion left to its submission found nothing to read
/// (`super::prelude_skipped` then starts that feature's history again). Only
/// a list of the graphics queue may read them: only those write them.
pub(super) fn converted_near(
    list: &HostList,
    render: [u32; 2],
    frame: u64,
) -> Option<([ID3D12Resource; 3], Claim)> {
    let (guides, claim) = {
        let mut state = kept();
        let held = state.stand_in(render, frame)?;
        state.observe_request(frame, crate::frame::current());
        held
    };
    for guide in &guides.textures {
        list.keep(guide);
    }
    Some((guides.textures.clone(), claim))
}

/// Lets the kept guides go, forgets that their making failed, and refuses
/// the ones being made: lists that used them keep them alive until they have
/// run.
pub(super) fn release_targets() {
    let old = kept().release();
    drop(old);
}

/// A camera cut at frame `cut`, or the title's frame reset (`None`): no
/// guides converted for a frame before it stand in after it
/// ([`GuidesState::cut`]). The reset makes the G-buffer's targets again, so
/// even the current frame's conversions show textures that are gone.
pub(super) fn cut(cut: Option<u64>) {
    let from = cut.unwrap_or_else(|| crate::frame::current().saturating_add(1));
    kept().cut(from);
}

/// A conversion of `frame`'s G-buffer recorded into `guides`. It counts for
/// the frames next to it ([`converted_near`]) only once its list is submitted
/// ([`Conversion::submitted`]): one let go before that wrote nothing.
///
/// Dropping it may let textures go, which is host calls: under no lock.
pub(super) struct Conversion {
    guides: Arc<GuideSet>,
    frame: u64,
    claim: Claim,
}

impl Conversion {
    /// Its list goes to the card behind every one noted so far. `read`: it
    /// has a G-buffer to read; else it writes the guides' defaults.
    pub(super) fn submitted(&self, read: bool) {
        note_submitted(&self.guides, read.then_some(self.frame), &self.claim);
    }

    /// One of `frame` into the guides kept, for tests that need no device.
    #[cfg(test)]
    pub(super) fn for_test(frame: u64) -> Conversion {
        let mut kept = kept();
        let guides = match &kept.slot {
            GuideSlot::Ready { textures, .. } => Arc::clone(textures),
            _ => panic!("no guides kept"),
        };
        let claim = kept.claim_write(&guides, frame, Use::Convert, Arc::ptr_eq).expect("no read waits for another frame");
        Conversion { guides, frame, claim }
    }
}

/// The conversion that holds `claim` on `guides` goes to the card, of `frame`
/// or (`None`) with their defaults. Under one lock, so no read is recorded
/// between the two.
fn note_submitted(guides: &Arc<GuideSet>, frame: Option<u64>, claim: &Claim) {
    let mut kept = kept();
    kept.converted(guides, frame, Arc::ptr_eq);
    claim.submitted();
}

/// Guides of stand-in textures, for tests that need no device.
#[cfg(test)]
fn test_guide_set() -> Arc<GuideSet> {
    let heap = Box::into_raw(crate::descriptor::test_view_heap());
    crate::object::add_ref(heap.cast());
    Arc::new(GuideSet {
        // SAFETY: the boxed test heap owns one reference above. Only its
        // IUnknown release runs, which takes back the box on the last drop.
        clear_heap: unsafe { ID3D12DescriptorHeap::from_raw(heap.cast()) },
        clear_gpu: 0,
        textures: std::array::from_fn(|_| crate::resource::copyback_tests::resource_interface()),
        hit_distance: Mutex::new(None),
    })
}

/// Keeps stand-in guides at `render` pixels, the conversion of frame
/// `converted` submitted into them (`None`: none yet): their textures.
#[cfg(test)]
pub(super) fn keep_converted_for_test(render: [u32; 2], converted: Option<u64>) -> [ID3D12Resource; 3] {
    let guides = test_guide_set();
    let textures = guides.textures.clone();
    let mut kept = kept();
    // A test's cut (`cut`) is not the next test's.
    kept.stand_in_from = 0;
    kept.waiting.clear();
    let old = std::mem::replace(
        &mut kept.slot,
        GuideSlot::Ready {
            size: render,
            textures: guides,
            converted,
        },
    );
    drop(kept);
    drop(old);
    textures
}

/// How often the guides were let go.
#[cfg(test)]
pub(super) fn generation() -> u64 {
    kept().generation
}

/// The view description of one of the title's targets, the host texture
/// `resource`: a plain 2D texture of `render` pixels, its first level read
/// in `format`, which the texture takes
/// (`crate::resource::HeldTexture::allows_srv_format`). Err where it is no
/// such texture.
pub(super) fn read_view(
    resource: &ID3D12Resource,
    format: u32,
    render: [u32; 2],
) -> Result<D3D12_SHADER_RESOURCE_VIEW_DESC, Fallback> {
    // SAFETY: a live resource.
    let desc = unsafe { resource.GetDesc() };
    let plain = desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D
        && desc.DepthOrArraySize == 1
        && desc.SampleDesc.Count == 1
        && (desc.Width, desc.Height) == (u64::from(render[0]), render[1]);
    if !plain {
        return Err(Fallback::Conversion);
    }
    Ok(D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT(format as i32),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                ..Default::default()
            },
        },
    })
}

/// The view written for a target that is not read: of no texture, so neither
/// the shader nor the debug layer ever looks at the target behind it.
fn null_view() -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                ..Default::default()
            },
        },
    }
}

impl Made {
    /// A slot of the ring no list holds.
    fn slot(&self) -> Result<Slot, Fallback> {
        self.ring
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .acquire()
            .map(|(index, token)| Slot {
                index,
                _token: token,
            })
            .ok_or(Fallback::RingFull)
    }

    /// Writes into `slot` five null SRVs plus the three color UAVs and the
    /// optional `hit_distance` UAV so `CLEAR_ONLY | CLEAR_HIT` clears `u3` to
    /// `0.0` without mutating the shared immutable `clear_heap`.
    ///
    /// # Safety
    /// No list recorded with the slot's table is still to run or running.
    unsafe fn write_clear_views(
        &self,
        device: &ID3D12Device,
        slot: &Slot,
        guides: &[ID3D12Resource; 3],
        hit_distance: &ID3D12Resource,
    ) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let first = slot.index * VIEWS;
        let cpu = |at: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu + (first + at) * self.step as usize,
        };
        let write = guide_uav_desc();
        let hit_write = hit_uav_desc();
        let null = null_view();
        // SAFETY: slot descriptors are exclusively owned by this pass; all
        // textures remain alive on the recording command list.
        unsafe {
            for i in 0..TOTAL_SRVS {
                device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null), cpu(i));
                crate::shows::wrote(cpu(i), None, "as ray reconstruction's null clear SRV");
            }
            for (i, guide) in guides.iter().enumerate() {
                let at = cpu(TOTAL_SRVS + i);
                device.CreateUnorderedAccessView(guide, None::<&ID3D12Resource>, Some(&write), at);
                crate::shows::wrote(at, Some(guide), "as ray reconstruction's clear guide UAV");
            }
            let hit_at = cpu(TOTAL_SRVS + 3);
            device.CreateUnorderedAccessView(hit_distance, None::<&ID3D12Resource>, Some(&hit_write), hit_at);
            crate::shows::wrote(hit_at, Some(hit_distance), "as ray reconstruction's clear hit-distance UAV");
        }
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: self.gpu + (first as u64) * u64::from(self.step),
        }
    }

    /// Writes into `slot` the views of a pass that reads `reads` and writes
    /// `guides`: the slot's table.
    ///
    /// # Safety
    /// No list recorded with the slot's table is still to run or running.
    unsafe fn write_views(
        &self,
        device: &ID3D12Device,
        slot: &Slot,
        textures: [&ID3D12Resource; READS],
        views: &[D3D12_SHADER_RESOURCE_VIEW_DESC; READS],
        hit: Option<&HitRead>,
        guides: [&ID3D12Resource; 3],
        hit_distance: Option<&ID3D12Resource>,
    ) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        let first = slot.index * VIEWS;
        let cpu = |at: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: self.cpu + (first + at) * self.step as usize,
        };
        let write = guide_uav_desc();
        let hit_write = hit_uav_desc();
        let null = null_view();
        const READ_BY: [&str; READS] = [
            "as ray reconstruction's view of the title's albedo target",
            "as ray reconstruction's view of the title's normal target",
            "as ray reconstruction's view of the title's specular target",
        ];
        const WRITE_BY: [&str; 3] = [
            "as ray reconstruction's view of its diffuse albedo guide",
            "as ray reconstruction's view of its specular albedo guide",
            "as ray reconstruction's view of its normals and roughness guide",
        ];
        // SAFETY: the slot's own descriptors of our heap, which the card does
        // not read now, by the caller; the title's targets and our guides,
        // live through the call.
        unsafe {
            for (i, by) in READ_BY.into_iter().enumerate() {
                let texture = textures[i];
                device.CreateShaderResourceView(Some(texture), Some(&views[i]), cpu(i));
                crate::shows::wrote(cpu(i), Some(texture), by);
            }
            if let Some(hit) = hit {
                let dist_tex = &hit.distance;
                device.CreateShaderResourceView(Some(dist_tex), Some(&hit.distance_view), cpu(READS));
                crate::shows::wrote(cpu(READS), Some(dist_tex), "as ray reconstruction's view of reflection hit distance");
                let owners_tex = &hit.owners;
                device.CreateShaderResourceView(Some(owners_tex), Some(&hit.owners_view), cpu(READS + 1));
                crate::shows::wrote(cpu(READS + 1), Some(owners_tex), "as ray reconstruction's view of reflection owners");
            } else {
                device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null), cpu(READS));
                crate::shows::wrote(cpu(READS), None, "as ray reconstruction's null hit-distance view");
                device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null), cpu(READS + 1));
                crate::shows::wrote(cpu(READS + 1), None, "as ray reconstruction's null reflection owners view");
            }
            for ((i, guide), by) in guides.into_iter().enumerate().zip(WRITE_BY) {
                let at = cpu(TOTAL_SRVS + i);
                device.CreateUnorderedAccessView(guide, None::<&ID3D12Resource>, Some(&write), at);
                crate::shows::wrote(at, Some(guide), by);
            }
            let hit_at = cpu(TOTAL_SRVS + 3);
            if let Some(hit_out) = hit_distance {
                device.CreateUnorderedAccessView(hit_out, None::<&ID3D12Resource>, Some(&hit_write), hit_at);
                crate::shows::wrote(hit_at, Some(hit_out), "as ray reconstruction's view of its specular hit distance guide");
            } else {
                device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&hit_write), hit_at);
                crate::shows::wrote(hit_at, None, "as ray reconstruction's null specular hit distance guide");
            }
        }
        D3D12_GPU_DESCRIPTOR_HANDLE {
            ptr: self.gpu + (first as u64) * u64::from(self.step),
        }
    }
}

/// Acquires one slot from the shared conversion descriptor ring, for tests
/// that deliberately exhaust all [`RING`] slots.
#[cfg(test)]
pub(super) fn acquire_ring_slot_for_test() -> Result<Slot, Fallback> {
    let device = &crate::host::host().ok_or(Fallback::Conversion)?.device;
    made(device)?.slot()
}

/// What a pass needs whatever it reads: its guides (with their immutable
/// `CLEAR_ONLY` descriptor heap) and a ring slot for source-conversion views.
struct Reserved {
    device: &'static ID3D12Device,
    made: &'static Made,
    guides: Arc<GuideSet>,
    /// Its right to write them, until its list is submitted.
    claim: Claim,
    hit_guide: Option<ID3D12Resource>,
    slot: Slot,
    render: [u32; 2],
    camera: Option<Camera>,
}

/// Reserves what `pass` needs for `list`, which holds the guides and our
/// heaps from here on until it is reset, after it has run. Err: the list
/// holds nothing new.
fn reserve(list: &HostList, pass: &Pass<'_>, want_hit: bool, as_: Use) -> Result<Reserved, Fallback> {
    let device = &crate::host::host().ok_or(Fallback::Conversion)?.device;
    let made = made(device)?;
    let (guides, claim) = guides(device, pass.render, pass.frame, as_)?;
    let hit_guide = if want_hit || pass.reads.hit.is_some() {
        guides.ensure_hit_distance(device, pass.render, pass.hit_room)
    } else {
        None
    };
    let slot = made.slot()?;
    for guide in &guides.textures {
        list.keep(guide);
    }
    if let Some(hit) = &hit_guide {
        list.keep(hit);
    }
    list.keep(&guides.clear_heap);
    list.keep(&made.heap);
    // Nothing fails from here on: the caller records the pass, which counts
    // once its list is submitted ([`Conversion`]).
    Ok(Reserved {
        device,
        made,
        guides,
        claim,
        hit_guide,
        slot,
        render: pass.render,
        camera: pass.camera,
    })
}

impl Reserved {
    /// Records the pass into `list`, with its barriers through `barrier`: the
    /// title's targets of `source` that are in a layout no compute shader reads
    /// (its brackets) to one it does, and the guides to the one it writes, in
    /// one call; behind the pass each back to the layout it came from. The
    /// targets with no barrier of their own are ordered by the global one of
    /// the call. Without a `source`, when `self.hit_guide` is `None` the pass
    /// writes the guides' defaults using `self.guides.clear_heap` (immutable,
    /// zero descriptor-ring slots needed); when `self.hit_guide` is `Some`, it
    /// uses `write_clear_views` on `self.made.heap` to clear `u3` to `0.0`.
    /// The guides' barriers are its only ones, and it reads no target.
    ///
    /// # Safety
    /// `list` is open. For `Some(source)`, no other list recorded with
    /// `self.slot` is still to run or running, and the slot, the guides and
    /// the title's targets live until `list` has run; each target is then in
    /// the layout its bracket takes it from, or with none in one that holds a
    /// compute shader's read. For `None`, `self.guides` (its textures and
    /// `clear_heap`) live until `list` has run.
    unsafe fn record(
        &self,
        list: &ID3D12GraphicsCommandList,
        source: Option<(&Reads, &Brackets)>,
        barrier: impl Fn(Option<&Global>, &[Texture]),
    ) {
        let pairs = self
            .guides
            .textures
            .each_ref()
            .map(|t| crate::barriers::around(t, WHOLE, LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS));
        let hit_pair = self
            .hit_guide
            .as_ref()
            .map(|t| crate::barriers::around(t, WHOLE, LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS));
        let side = |side: usize| -> Vec<Texture> {
            source
                .iter()
                .flat_map(|(_, brackets)| brackets.side(side))
                .chain(pairs.iter().map(|pair| pair[side]))
                .chain(hit_pair.iter().map(|pair| pair[side]))
                .collect()
        };
        let (there, back) = (side(0), side(1));
        let globals = source.map(|_| crate::barriers::global_compute_read());
        let [before, after] = [0, 1].map(|i| globals.as_ref().map(|g| &g[i]));
        let constants = match source {
            Some((reads, _)) => {
                let mut c = constants(self.render, self.camera, reads.decode_srgb);
                if self.hit_guide.is_some() {
                    if let Some(hit) = &reads.hit {
                        c.flags |= HAS_HIT | if hit.half_res { HALF_HIT } else { 0 };
                    } else {
                        c.flags |= CLEAR_HIT;
                    }
                }
                c
            }
            None => {
                let mut c = clear_constants(self.render);
                if self.hit_guide.is_some() {
                    c.flags |= CLEAR_HIT;
                }
                c
            }
        };
        let [width, height] = self.render;
        // SAFETY: an open list and live textures/heaps by the caller; our
        // conversion heap, root signature and pipeline live as long as the
        // process; `clear_heap` is immutable and co-owned with `self.guides`;
        // constants match the root signature's count.
        unsafe {
            let (heap, table) = match source {
                Some((reads, _)) => (
                    self.made.heap.clone(),
                    self.made.write_views(
                        self.device,
                        &self.slot,
                        reads.textures.each_ref().map(|t| &t.texture),
                        &reads.views,
                        reads.hit.as_ref(),
                        self.guides.textures.each_ref(),
                        self.hit_guide.as_ref(),
                    ),
                ),
                None if self.hit_guide.is_some() => (
                    self.made.heap.clone(),
                    self.made.write_clear_views(
                        self.device,
                        &self.slot,
                        &self.guides.textures,
                        self.hit_guide.as_ref().unwrap(),
                    ),
                ),
                None => (
                    self.guides.clear_heap.clone(),
                    D3D12_GPU_DESCRIPTOR_HANDLE {
                        ptr: self.guides.clear_gpu,
                    },
                ),
            };
            list.SetDescriptorHeaps(&[Some(heap)]);
            list.SetComputeRootSignature(&self.made.root);
            list.SetPipelineState(&self.made.pipeline);
            list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const constants).cast(), 0);
            list.SetComputeRootDescriptorTable(1, table);
            barrier(before, &there);
            list.Dispatch(width.div_ceil(GROUP), height.div_ceil(GROUP), 1);
            barrier(after, &back);
        }
    }
}

/// Overwrites visible water only. A separate entry keeps the opaque shader and
/// its descriptor budget unchanged when the prepass is absent or disabled.
pub(super) fn water(
    list: &HostList,
    guides: &super::Guides,
    camera: Option<Camera>,
    pair: &super::hit::SnapshotPair,
    producer: Arc<super::water::Producer>,
    scene: &ID3D12Resource,
    depth_format: DXGI_FORMAT,
) -> Option<()> {
    static WATER: OnceLock<Result<Made, String>> = OnceLock::new();
    let device = &crate::host::host()?.device;
    let made = WATER.get_or_init(|| {
        Made::new(device, windows::core::s!("water")).inspect_err(|e| {
            tracing::warn!("ray reconstruction: water guides unavailable: {e} (said once)");
        })
    }).as_ref().ok()?;
    let slot = made.slot().ok()?;
    let [surface, depth] = &pair.textures;
    let size = pair.grid;
    let views = [
        read_view(surface, super::water::SURFACE.0 as u32, size).ok()?,
        read_view(depth, super::water::DEPTH.0 as u32, size).ok()?,
        read_view(scene, depth_format.0 as u32, size).ok()?,
    ];
    let outputs = [&guides.diffuse_albedo, &guides.specular_albedo, &guides.normals_roughness];
    let hit = guides.specular_hit_distance.as_ref();
    let mut c = constants(size, camera, false);
    if hit.is_some() {
        c.flags |= HAS_HIT;
    }
    let global = crate::barriers::global_compute_read();
    let pairs = outputs.into_iter().chain(hit)
        .map(|t| crate::barriers::around(t, WHOLE, LAYOUT_COMMON, ACCESS_UNORDERED_ACCESS));
    let mut before = Vec::with_capacity(4);
    let mut after = Vec::with_capacity(4);
    for [a, b] in pairs {
        before.push(a);
        after.push(b);
    }
    // The title list can run repeatedly with different prelude outcomes. Its
    // volatile t0 starts null and is enabled only by a successful submission.
    let prelude = list.rr.prelude();
    if let Some(pass) = &prelude {
        pass.water.set(WaterView {
            producer,
            submitted: OnceLock::new(),
            surface: surface.clone(),
            desc: views[0],
            cpu: D3D12_CPU_DESCRIPTOR_HANDLE { ptr: made.cpu + slot.index * VIEWS * made.step as usize },
        }).ok()?;
    }
    // SAFETY: the evaluation list owns the guides and keeps the inputs through
    // completion. The exclusive slot is transferred to it below. Both inline
    // and prelude conversions return every guide to COMMON before this point.
    unsafe {
        let table = made.write_views(device, &slot, [surface, depth, scene], &views, None, outputs, hit);
        if let Some(pass) = prelude {
            pass.select_water(false);
        }
        list.list.SetDescriptorHeaps(&[Some(made.heap.clone())]);
        list.list.SetComputeRootSignature(&made.root);
        list.list.SetPipelineState(&made.pipeline);
        list.list.SetComputeRoot32BitConstants(0, CONSTANTS, (&raw const c).cast(), 0);
        list.list.SetComputeRootDescriptorTable(1, table);
        crate::barriers::record_global(list, Some(&global[0]), &before);
        list.list.Dispatch(size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1);
        crate::barriers::mark_dirty(list, crate::barriers::DIRTY_ALL);
        crate::barriers::record_global(list, Some(&global[1]), &after);
    }
    list.hold(Box::new(slot));
    Some(())
}

/// The name of the pass on the card's clock (`crate::cardzones`).
pub(crate) const ZONE: &str = "layer: Ray Reconstruction guides";

/// Records `pass` into `list`: the guides from the title's targets, those of
/// them the list has in another layout moved by `brackets`. The title's
/// state is set again by its next draw or dispatch. Ok: the guides, in the
/// common layout once the list has run to here, the hit distance guide, and
/// the conversion, for the list's submission. Err: nothing was recorded.
pub(super) fn record(
    list: &HostList,
    state: &mut crate::draw::State,
    pass: &Pass<'_>,
    brackets: &Brackets,
) -> Result<([ID3D12Resource; 3], Option<ID3D12Resource>, Conversion), Fallback> {
    let reserved = reserve(list, pass, pass.reads.hit.is_some(), Use::Convert)?;
    crate::cardzones::own(list, ZONE);
    #[cfg(feature = "diagnostics")]
    list.note_op(|| "Ray Reconstruction guides (ours): the title's G-buffer converted".to_owned());
    // SAFETY: the list is open; the slot was free and is this pass's alone.
    // The list keeps the guides, the slot (below) and the title's targets,
    // whose layouts `brackets` has by the list's own barriers and draws
    // (`super::place`).
    unsafe {
        reserved.record(
            &list.list,
            Some((pass.reads, brackets)),
            |global, textures| crate::barriers::record_global(list, global, textures),
        );
    }
    state.after_foreign(list);
    let Reserved { guides, claim, hit_guide, slot, .. } = reserved;
    let textures = guides.textures.clone();
    let hit = if pass.reads.hit.is_some() {
        hit_guide
    } else {
        None
    };
    let conversion = Conversion {
        guides: Arc::clone(&guides),
        frame: pass.frame,
        claim,
    };
    list.hold(Box::new((guides, slot)));
    Ok((textures, hit, conversion))
}

/// The first SRV of the water slot, owned by the evaluation list.
struct WaterView {
    producer: Arc<super::water::Producer>,
    submitted: OnceLock<()>,
    surface: ID3D12Resource,
    desc: D3D12_SHADER_RESOURCE_VIEW_DESC,
    cpu: D3D12_CPU_DESCRIPTOR_HANDLE,
}

/// A pass left to the submission of the list it was prepared for
/// (`super::Place::Prelude`): it runs in a list of the layer's just ahead of
/// that one, each time that one runs, with barriers from the layouts the
/// lists submitted before it left the title's targets in. Which targets it
/// reads is known only then ([`super::settle`]), so its views are written
/// then too.
pub(crate) struct Prelude {
    reserved: Reserved,
    water: OnceLock<WaterView>,
    /// Whether a successful evaluation awaits the final water selection.
    pub(crate) pending_water: super::water::Pending,
    /// The frame the dispatch was recorded in.
    pub(super) frame: u64,
    /// The pass that was the latest submitted at the recording, and its
    /// targets.
    pub(super) picked: super::gbuffer::Bound,
    pub(super) reads: Reads,
    /// Per-RR-feature history invalidation token marked when this prelude
    /// cannot read a G-buffer at submission and writes neutral defaults.
    pub(crate) history: super::HistoryToken,
    /// Until its submission, evaluations of the feature recorded beside it
    /// start the history again.
    waits: super::PreludeWait,
    /// Sorted host-texture keys (`Arc::as_ptr`) that the dispatch list had
    /// already written or transitioned on subresource 0 before the RR
    /// evaluation was recorded ([`HostList::rr_interfered_before_now`]).
    /// Checked during submission-time reconciliation ([`super::settle`]) so a
    /// replacement pass (`Latest::Another`) cannot bypass local-write or
    /// local-transition exclusion.
    interfered_before_eval: Vec<usize>,
}

/// What a [`Prelude`] reads, at its submission.
pub(crate) struct Source {
    /// Same recording and submission as when the dispatch was prepared.
    pub(crate) original: bool,
    reads: Reads,
    brackets: Brackets,
    /// By host copy, each once, and whether the pass moves it to another
    /// layout and back.
    pub(crate) textures: Vec<(usize, bool)>,
}

impl Source {
    /// How a pass reads `reads` behind every list submitted so far. Err: one
    /// of them is in a layout it cannot be read from, or in none (a list
    /// submitted since the dispatch's recording gave its memory away).
    pub(super) fn of(reads: Reads) -> Result<Source, Fallback> {
        let mut brackets = Brackets::default();
        let mut textures: Vec<(usize, bool)> = Vec::with_capacity(MAX_READS);
        for texture in &reads.textures {
            let key = Arc::as_ptr(texture) as usize;
            if textures.iter().any(|&(k, _)| k == key) {
                continue;
            }
            if !crate::barriers::takes_compute_read(texture) {
                return Err(Fallback::Layout);
            }
            let layout = texture.layout_of(0).ok_or(Fallback::Layout)?;
            let moved =
                match crate::barriers::classify_compute_read(layout).ok_or(Fallback::Layout)? {
                    ReadBracket::AlreadyReadable => false,
                    ReadBracket::Transition { .. } => {
                        brackets.add(texture, layout)?;
                        true
                    }
                };
            textures.push((key, moved));
        }
        // `reads.hit` holds owned snapshots resting in `NON_PIXEL_SHADER_RESOURCE`,
        // so it needs no title-layout bracket in `Source::of` and survives even
        // when the title discards its source textures to `LAYOUT_UNDEFINED`.
        Ok(Source {
            original: false,
            reads,
            brackets,
            textures,
        })
    }

    /// The host textures it reads.
    pub(super) fn held(&self) -> &[Arc<HostTexture>; READS] {
        &self.reads.textures
    }

    /// Sets the submission-settled reflection hit-distance snapshot input.
    pub(super) fn set_hit(&mut self, hit: Option<HitRead>) {
        self.reads.hit = hit;
    }
}

/// Leaves `pass`, which reads the targets of `picked`, to the submission of
/// `list`. Err: the list holds nothing new.
pub(super) fn ahead(
    list: &HostList,
    pass: &Pass<'_>,
    picked: super::gbuffer::Bound,
    history: super::HistoryToken,
    want_hit: bool,
) -> Result<Prelude, Fallback> {
    let reserved = reserve(list, pass, want_hit, Use::ConvertOrClear)?;
    Ok(Prelude {
        reserved,
        water: OnceLock::new(),
        pending_water: Default::default(),
        frame: pass.frame,
        picked,
        reads: pass.reads.clone(),
        waits: history.wait(),
        history,
        interfered_before_eval: list.rr_interfered_before_now(),
    })
}

impl Prelude {
    /// The pass goes to the card just ahead of its list's submission, with a
    /// G-buffer to read (`read`) or writing the guides' defaults
    /// ([`Conversion::submitted`]).
    pub(crate) fn submitted(&self, read: bool) {
        note_submitted(&self.reserved.guides, read.then_some(self.frame), &self.reserved.claim);
        self.waits.submitted();
    }

    /// A snapshot belongs to only the first submission, even when that one clears.
    pub(crate) fn claim_water(&self) -> bool {
        self.water.get().is_some_and(|view| view.producer.claim(&view.submitted))
    }

    /// A null surface returns zero, so a neutral clear stays neutral.
    ///
    /// # Safety
    /// The evaluation list holds its slot and has no execution in flight.
    pub(crate) unsafe fn select_water(&self, converted: bool) {
        if let Some(view) = self.water.get() {
            let resource = converted.then_some(&view.surface);
            // SAFETY: exclusive descriptor by caller, matching live texture or typed null.
            unsafe { self.reserved.device.CreateShaderResourceView(resource, Some(&view.desc), view.cpu) };
            crate::shows::wrote(view.cpu, resource, "as ray reconstruction's water surface");
        }
    }

    /// Whether the dispatch list had already written or transitioned
    /// subresource 0 of `texture` before recording its RR evaluation.
    pub(super) fn interfered_before_eval(&self, texture: &Arc<HostTexture>) -> bool {
        let key = Arc::as_ptr(texture) as usize;
        self.interfered_before_eval.binary_search(&key).is_ok()
    }
    /// The guides, in the common layout once the pass has run.
    pub(super) fn guides(&self) -> [ID3D12Resource; 3] {
        self.reserved.guides.textures.clone()
    }

    /// The specular hit-distance guide, in the common layout once the pass has
    /// run, when one was allocated for this prelude.
    pub(super) fn hit_guide(&self) -> Option<ID3D12Resource> {
        self.reserved.hit_guide.clone()
    }

    /// The size of the dispatch's render, and of its guides.
    pub(super) fn render(&self) -> [u32; 2] {
        self.reserved.render
    }

    /// Records the pass into `list`, a list of the layer's own: it converts
    /// `source` through this prelude's own reserved ring slot, or without a
    /// source writes the guides' neutral defaults through the guides'
    /// immutable `clear_heap` (zero ring slots needed).
    ///
    /// # Safety
    /// `list` is open and runs right behind the lists `source` was worked out
    /// behind ([`Source::of`]), ahead of the list the pass was prepared for,
    /// which is not reset before that and holds the targets of `source`. No
    /// other list recorded with this prelude's reserved slot is still to run
    /// or running while `source` is `Some`.
    pub(crate) unsafe fn record(
        &self,
        list: &ID3D12GraphicsCommandList7,
        source: Option<&Source>,
    ) {
        // SAFETY: as the caller promises; the list the pass was prepared for
        // keeps the guides, their clear heap, and this pass with its slot.
        unsafe {
            self.reserved.record(
                list,
                source.map(|s| (&s.reads, &s.brackets)),
                |global, textures| crate::barriers::record_global_on(list, global, textures),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The shader's arithmetic, line for line, for the cases below: the
    /// GPU's run of it is not part of these tests.
    mod model {
        pub(super) fn oct24(gba: [u8; 3]) -> [f32; 3] {
            let p = u32::from(gba[0]) | (u32::from(gba[1]) << 8) | (u32::from(gba[2]) << 16);
            let e = [
                (p & 0xfff) as f32 / 2047.5 - 1.0,
                ((p >> 12) & 0xfff) as f32 / 2047.5 - 1.0,
            ];
            let mut n = [e[0], e[1], 1.0 - e[0].abs() - e[1].abs()];
            if n[2] < 0.0 {
                let sign = |v: f32| if v >= 0.0 { 1.0 } else { -1.0 };
                n = [
                    (1.0 - n[1].abs()) * sign(n[0]),
                    (1.0 - n[0].abs()) * sign(n[1]),
                    n[2],
                ];
            }
            let l = n[0] * n[0] + n[1] * n[1] + n[2] * n[2];
            if l > 1e-12 {
                n.map(|v| v / l.sqrt())
            } else {
                [0.0, 0.0, 1.0]
            }
        }

        /// `EnvBRDFApprox2` for one channel of `f0` (its green: the bias's
        /// hack reads green).
        pub(super) fn env_brdf(f0: f32, alpha: f32, nov: f32) -> f32 {
            let nov = nov.abs().clamp(0.0, 1.0);
            let x = [1.0, nov, nov * nov, nov * nov * nov];
            let y = [1.0, alpha, alpha * alpha, alpha * alpha * alpha];
            let m1 = [[0.99044, -1.28514], [1.29678, -0.755907]];
            let m2 = [
                [1.0, 2.92338, 59.4188],
                [20.3225, -27.0302, 222.592],
                [121.563, 626.13, 316.627],
            ];
            let m3 = [[0.0365463, 3.32707], [9.0632, -9.04756]];
            let m4 = [
                [1.0, 3.59685, -1.36772],
                [9.04401, -16.3174, 9.22949],
                [5.56589, 19.7886, -20.2123],
            ];
            let mul2 = |m: [[f32; 2]; 2], v: [f32; 2]| {
                [
                    m[0][0] * v[0] + m[0][1] * v[1],
                    m[1][0] * v[0] + m[1][1] * v[1],
                ]
            };
            let mul3 =
                |m: [[f32; 3]; 3], v: [f32; 3]| m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2]);
            let dot2 = |a: [f32; 2], b: [f32; 2]| a[0] * b[0] + a[1] * b[1];
            let dot3 = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
            let mut bias = dot2(mul2(m1, [x[0], x[1]]), [y[0], y[1]])
                / dot3(mul3(m2, [x[0], x[1], x[3]]), [y[0], y[1], y[3]]);
            let scale = dot2(mul2(m3, [x[0], x[1]]), [y[0], y[1]])
                / dot3(mul3(m4, [x[0], x[2], x[3]]), [y[0], y[1], y[3]]);
            bias *= (f0 * 50.0).clamp(0.0, 1.0);
            f0 * scale.max(0.0) + bias.max(0.0)
        }
    }

    fn near(a: [f32; 3], b: [f32; 3]) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3)
    }

    #[test]
    fn sky_check_ignores_metadata_alpha_channels_and_keeps_oct24_gba() {
        assert!(SOURCE.contains("if (!any(normal_texel.gba) && !any(albedo.rgb) && !any(specular.rgb))"));
        assert!(!SOURCE.contains("if (!any(normal_texel) && !any(albedo) && !any(specular))"));
        assert!(!SOURCE.contains("!any(normal_texel.rgb)"));
    }

    #[test]
    fn water_hlsl_compiles_and_rejects_occluded_surfaces() {
        let code = crate::host::compile(SOURCE, windows::core::s!("water"), windows::core::s!("cs_5_1")).unwrap();
        assert!(!code.is_empty());
        let water = SOURCE.split_once("void water(").unwrap().1.split_once("void main(").unwrap().0;
        assert!(water.contains("scene >= 0 && scene <= depth"));
        assert!(water.contains("!isfinite(depth) || !isfinite(scene)"));
        assert!(water.contains("hit_out[id.xy] = 0"));
    }

    #[test]
    fn convert_hlsl_compiles_under_fxc() {
        let code = crate::host::compile(
            SOURCE,
            windows::core::s!("main"),
            windows::core::s!("cs_5_1"),
        );
        let code = code.unwrap_or_else(|e| panic!("the guides' pass does not compile: {e}"));
        assert!(!code.is_empty());
    }

    #[test]
    fn oct24_extracts_x_from_low_12_bits_and_y_from_high_12_bits() {
        // The shader reads the bits so.
        assert!(SOURCE.contains("uint p = b.x | (b.y << 8) | (b.z << 16);"));
        assert!(SOURCE.contains("float2(p & 0xfff, (p >> 12) & 0xfff) / 2047.5 - 1.0"));
        // Low 12 bits 0xfff (+1), high 12 bits 0x800 (just above 0): +X.
        // Bytes, green lowest: 0x800fff.
        let x = model::oct24([0xff, 0x0f, 0x80]);
        assert!(near(x, [1.0, 0.0, 0.0]), "{x:?}");
        // The halves swapped (0xfff800): +Y, so neither half is read twice.
        let y = model::oct24([0x00, 0xf8, 0xff]);
        assert!(near(y, [0.0, 1.0, 0.0]), "{y:?}");
        // Both halves at the middle (2047 and 2048 of 4095): the +Z pole.
        let z = model::oct24([0xff, 0x07, 0x80]);
        assert!(near(z, [0.0, 0.0, 1.0]), "{z:?}");
    }

    #[test]
    fn specular_nov_clamps_after_absolute_value_for_back_facing_normals() {
        assert!(SOURCE.contains("NoV = saturate(abs(NoV));"));
        assert!(
            SOURCE.contains("n_dot_v = dot(n, -ray);"),
            "not clamped before the fit"
        );
        assert!(!SOURCE.contains("saturate(dot(n, -ray))"));
        let (f0, alpha) = (0.04, 0.25);
        assert_eq!(
            model::env_brdf(f0, alpha, -0.6),
            model::env_brdf(f0, alpha, 0.6),
            "back facing reads as front"
        );
        assert_eq!(
            model::env_brdf(f0, alpha, 1.0001),
            model::env_brdf(f0, alpha, 1.0),
            "past 1 reads as 1"
        );
        assert_ne!(
            model::env_brdf(f0, alpha, 0.2),
            model::env_brdf(f0, alpha, 0.9),
            "positive control: NoV matters"
        );
        // By hand from the guide's matrices, smooth (alpha 0) and head on
        // (NoV 1): bias (0.99044 - 1.28514) / 63.34218 < 0, so 0; scale
        // 3.3636163 / 3.22913 = 1.041647.
        assert!((model::env_brdf(0.04, 0.0, 1.0) - 0.04 * 1.041647).abs() < 1e-5);
    }

    #[test]
    fn water_reserves_both_placements_and_the_guide_margin() {
        let room = ROOM_TO_MAKE + 8;
        assert!(water_budget(room, [3, 5]));
        assert!(!water_budget(room - 1, [3, 5]));
        assert!(!water_budget(room, [0, 5]));
        assert!(!water_budget(u64::MAX, [u64::MAX, 1]));
    }

    #[test]
    fn guide_sizes_reject_zero_and_overflow() {
        // RGBA16F (8 B/px) x 3 guides + R16F (2 B/px) x 1 hit guide = 26 B/px.
        assert_eq!(guide_bytes([1920, 1080]), Some(1920 * 1080 * 24));
        assert_eq!(guide_bytes([0, 1080]), None);
        assert_eq!(guide_bytes([1920, 0]), None);
        assert_eq!(guide_bytes([u32::MAX, u32::MAX]), None);
        // D3D12's largest 2D texture side is 16384.
        assert!(guide_bytes([16384, 16384]).is_some());
        assert_eq!(guide_bytes([16385, 1]), None);
    }

    #[test]
    fn guides_take_what_the_device_says_or_whole_placements() {
        let bytes = placed_bytes(10 << 20, 1, 3);
        assert_eq!(bytes, 30 << 20);
        for none in [0, u64::MAX] {
            assert_eq!(placed_bytes(none, 3, 3), 3 * 65536);
            assert_eq!(placed_bytes(none, 3 * 65536, 3), 3 * 65536);
            assert_eq!(placed_bytes(none, 3 * 65537, 3), 6 * 65536);
        }
        assert_eq!(placed_bytes(u64::MAX - 1, 1, 3), u64::MAX);
    }

    #[test]
    fn optional_hit_cannot_veto_three_guides() {
        let hit_slot = |room: Option<u64>, want_hit: bool, slot: &Mutex<Option<u32>>, allocs: &mut u32| -> Option<u32> {
            if !want_hit {
                return None;
            }
            ensure_hit_with(
                slot,
                SIZE,
                room,
                || 3 * MIB,
                || {
                    *allocs += 1;
                    Some(*allocs)
                },
            )
        };

        // Cold 542 MiB: three 10 MiB guides fit the 512 MiB reserve exactly, leaving
        // 512 MiB for the optional 3 MiB hit guide -> no fourth allocation with or without a route.
        for want_hit in [false, true] {
            let state = Mutex::new(holding(GuideSlot::Empty));
            let (room, _) = admit_guides_with(&state, SIZE, 1, Some(542 * MIB), 10, Use::Convert, || 10, || 10 * MIB);
            let room = room.expect("three mandatory guides must be admitted at 542 MiB");
            let slot = Mutex::new(None);
            let mut allocs = 0;
            assert!(hit_slot(room, want_hit, &slot, &mut allocs).is_none());
            assert_eq!(allocs, 0);
        }

        // Cold 545 MiB: three 10 MiB guides leave 515 MiB -> optional 3 MiB hit guide
        // allocates only when requested, and caches on reuse.
        {
            let state = Mutex::new(holding(GuideSlot::Empty));
            let (room, _) = admit_guides_with(&state, SIZE, 1, Some(545 * MIB), 10, Use::Convert, || 10, || 10 * MIB);
            let room = room.expect("three mandatory guides must be admitted at 545 MiB");
            let slot = Mutex::new(None);
            let mut allocs = 0;
            assert!(hit_slot(room, false, &slot, &mut allocs).is_none());
            assert_eq!(allocs, 0);
            assert_eq!(hit_slot(room, true, &slot, &mut allocs), Some(1));
            assert_eq!(allocs, 1);
            assert_eq!(hit_slot(room, true, &slot, &mut allocs), Some(1));
            assert_eq!(allocs, 1);
        }

        // Warm 515 MiB: already resident guides cost 0 bytes, so the optional 3 MiB
        // hit guide fits without charging the three guides a second time.
        {
            let state = Mutex::new(ready(SIZE));
            let (room, _) = admit_guides_with(&state, SIZE, 1, Some(515 * MIB), 10, Use::Convert, || 10, || {
                panic!("size query must not run when guides are already resident")
            });
            let room = room.expect("resident guides must remain admitted at 515 MiB");
            let slot = Mutex::new(None);
            let mut allocs = 0;
            assert_eq!(hit_slot(room, true, &slot, &mut allocs), Some(1));
            assert_eq!(allocs, 1);
        }
    }

    #[test]
    fn admit_guides_drops_lock_during_size_query_and_rechecks_residency() {
        let state = Mutex::new(holding(GuideSlot::Empty));
        let (room, _) = admit_guides_with(&state, SIZE, 1, Some(515 * MIB), 10, Use::Convert, || 10, || {
            let mut locked = state
                .try_lock()
                .expect("GUIDES_KEPT must not be held while querying resource allocation info");
            *locked = ready(SIZE);
            10 * MIB
        });
        let room = room.expect("guides made resident during size query must be admitted at 515 MiB");
        assert_eq!(room, Some(515 * MIB));
        let slot = Mutex::new(None);
        let mut allocs = 0;
        let hit = ensure_hit_with(
            &slot,
            SIZE,
            room,
            || 3 * MIB,
            || {
                allocs += 1;
                Some(allocs)
            },
        );
        assert_eq!(hit, Some(1));
        assert_eq!(allocs, 1);
    }

    const SIZE: [u32; 2] = [2560, 1440];
    const MIB: u64 = 1 << 20;
    /// What the guides take in the cases below.
    const TAKE: u64 = 90 * MIB;

    type State = GuidesState<&'static str>;

    fn holding(slot: GuideSlot<&'static str>) -> State {
        GuidesState {
            had: false,
            generation: 7,
            last_request: None,
            slot,
            stand_in_from: 0,
            waiting: Vec::new(),
        }
    }

    fn ready(size: [u32; 2]) -> State {
        holding(GuideSlot::Ready {
            size,
            textures: "guides",
            converted: None,
        })
    }

    fn empty<T>(slot: &GuideSlot<T>) -> bool {
        matches!(slot, GuideSlot::Empty)
    }

    #[test]
    fn idle_guide_trim_waits_for_age_and_current_claims() {
        let mut state = ready(SIZE);
        state.note_request(100);
        assert!(state.take_idle(219, |_| true).is_none());
        assert!(state.take_idle(99, |_| true).is_none());
        let claim = state.claim(220, Use::Convert);
        assert!(state.take_idle(341, |_| true).is_none());
        claim.submitted();
        assert!(state.take_idle(339, |_| true).is_none());
        assert!(state.take_idle(340, |_| false).is_none());
        assert!(state.take_idle(340, |_| true).is_some());
        assert!(empty(&state.slot));
        assert!(state.take_idle(500, |_| true).is_none());
    }

    #[test]
    fn idle_guide_trim_preserves_admission_and_fresh_history() {
        let mut state = ready(SIZE);
        state.had = true;
        state.note_request(100);
        state.converted(&"guides", Some(100), |a, b| a == b);
        assert!(state.converted_near(SIZE, 102).is_some());
        assert!(state.converted_near(SIZE, 220).is_none());
        assert!(state.take_idle(220, |_| true).is_some());
        assert!(state.had);
        assert!(state.admitted(SIZE, TAKE, Some(0), 221, Use::Convert).0.is_ok());
        let Ok(Begun::Make { generation, .. }) = state.begin(true, SIZE, TAKE) else { panic!("make") };
        assert!(state.take_idle(500, |_| true).is_none());
        assert!(state.finish(true, generation, SIZE, 221, Some("new")).0.is_ok());
        assert!(state.converted_near(SIZE, 221).is_none());
        state.cut(222);
        state.converted(&"new", Some(221), |a,b| a == b);
        assert!(state.converted_near(SIZE, 222).is_none());
        state.converted(&"new", Some(222), |a,b| a == b);
        assert!(state.converted_near(SIZE, 222).is_some());
    }

    #[test]
    fn idle_guide_trim_active_dispatch_resize_and_reenable() {
        let mut state = ready(SIZE);
        state.had = true;
        for frame in 1..=240 {
            assert!(state.admitted(SIZE, 0, Some(0), frame, Use::Convert).0.is_ok());
            assert!(state.take_idle(frame, |_| true).is_none());
        }
        // An older request on another list must not age the set prematurely.
        state.note_request(100);
        assert!(state.take_idle(359, |_| true).is_none());
        let next = [1920, 1080];
        let (admitted, old) = state.admitted(next, TAKE, Some(0), 360, Use::Convert);
        assert!(admitted.is_ok());
        assert!(matches!(old, GuideSlot::Ready { size: SIZE, .. }));
        let Ok(Begun::Make { generation, .. }) = state.begin(true, next, TAKE) else { panic!("resize") };
        // Disable invalidates the outstanding maker; its result cannot be kept.
        state.release();
        assert!(state.finish(true, generation, next, 361, Some("old")).0.is_err());
        assert!(state.begin(false, next, TAKE).is_err());
        let Ok(Begun::Make { generation, .. }) = state.begin(true, next, TAKE) else { panic!("reenable") };
        assert!(state.finish(true, generation, next, 362, Some("new")).0.is_ok());
        assert!(state.take_idle(481, |_| true).is_none());
        assert!(state.take_idle(482, |_| true).is_some());
    }

    #[test]
    fn idle_guide_trim_uses_observation_not_old_recording_frame() {
        let state = Mutex::new(ready(SIZE));
        state.lock().unwrap().note_request(100);
        let (verdict, old) = admit_guides_with(&state, SIZE, 1, None, 100, Use::Convert,
            || 500, || panic!("existing ready guide must not need allocation info"));
        assert!(verdict.is_ok() && empty(&old));
        let mut guard = state.lock().unwrap();
        // Preflight has recorded no GPU claim yet, but just observed the request.
        assert!(guard.take_idle(500, |_| true).is_none());
        assert!(guard.take_idle(619, |_| true).is_none());
        // Delayed reserve/claim observes the later current frame as well.
        let claim = guard.claim(100, Use::Convert);
        guard.observe_request(100, 550);
        assert!(guard.take_idle(670, |_| true).is_none());
        drop(claim);
        assert!(guard.take_idle(669, |_| true).is_none());
        assert!(guard.take_idle(670, |_| true).is_some());
    }

    #[test]
    fn idle_guide_trim_excludes_failed_and_held_sets() {
        let mut state = GuidesState::new();
        let held = Arc::new(1);
        state.slot = GuideSlot::Ready { size: SIZE, textures: Arc::clone(&held), converted: None };
        state.note_request(10);
        assert!(state.take_idle(130, |x| Arc::strong_count(x) == 1).is_none());
        drop(held);
        assert!(state.take_idle(130, |x| Arc::strong_count(x) == 1).is_some());
        state.slot = GuideSlot::Failed { size: SIZE, at: 130, low: true };
        state.note_request(130);
        assert!(state.take_idle(250, |_| true).is_none());
        state.release();
        assert!(state.last_request.is_none());
    }

    #[test]
    fn idle_guide_trim_only_known_pressure_above_target() {
        assert!(!idle_guide_pressure(0, 100, 0));
        assert!(!idle_guide_pressure(100, 89, 90));
        assert!(!idle_guide_pressure(100, 90, 90));
        assert!(idle_guide_pressure(100, 91, 90));
    }

    fn check_skipped_frame(kind: u32, why: Fallback) {
        use crate::host::pix_test_support::mock_host_list;

        let alone = crate::rr::Alone::new();
        alone.active();
        let (list, _log) = mock_host_list();
        if why == Fallback::Stale {
            crate::rr::gbuffer::submit_for_test(SIZE, 5);
        }

        let guides = test_guide_set();
        let live = Arc::downgrade(&guides);
        let (prior, _prior_log) = mock_host_list();
        prior.hold(Box::new(Arc::clone(&guides)));
        kept().slot = GuideSlot::Ready {
            size: SIZE,
            textures: guides,
            converted: None,
        };
        for (room, without, keep) in [
            (None, UNUSED_AFTER, true),
            (Some(256 * MIB), UNUSED_AFTER, true),
            // A lone frame without a G-buffer: the next one uses them.
            (Some(0), 0, true),
            (Some(0), UNUSED_AFTER - 1, true),
            (Some(256 * MIB - 1), UNUSED_AFTER, false),
        ] {
            crate::rr::FALLBACK_STREAK.store(without, Relaxed);
            let result = crate::rr::preflight(&list, Some(kind), SIZE, 8, room);
            assert_eq!(result.err(), Some(why), "headroom {room:?}");
            assert_eq!(
                kept().ready(SIZE, 0, Use::Convert),
                keep,
                "{why:?}, headroom {room:?}, {without} frames without"
            );
        }
        assert_eq!(live.strong_count(), 1, "held by the prior list");
        drop(prior);
        assert!(live.upgrade().is_none(), "no cache reference left");
    }

    #[test]
    fn skipped_frame_releases_guides_under_pressure_without_a_gbuffer() {
        check_skipped_frame(0, Fallback::NoGbuffer);
    }

    #[test]
    fn skipped_frame_releases_guides_under_pressure_with_a_stale_gbuffer() {
        check_skipped_frame(0, Fallback::Stale);
    }

    #[test]
    fn skipped_frame_releases_guides_under_pressure_on_a_compute_queue() {
        check_skipped_frame(2, Fallback::Queue);
    }

    /// The caller at `SIZE` is told to make guides: for what generation.
    fn told_to_make(state: &mut State) -> u64 {
        match state.begin(true, SIZE, TAKE) {
            Ok(Begun::Make { generation, .. }) => generation,
            Ok(Begun::Kept(_)) => panic!("there were guides"),
            Err(why) => panic!("refused: {why:?}"),
        }
    }

    #[test]
    fn guides_are_made_only_with_room_to_spare_and_asked_for_again_each_frame() {
        let ask =
            |state: &mut State, headroom, frame| state.admitted(SIZE, TAKE, headroom, frame, Use::Convert).0;
        let mut state = State::new();
        assert_eq!(ask(&mut state, Some(TAKE + 512 * MIB), 1), Ok(()));
        assert_eq!(
            ask(&mut state, Some(TAKE + 512 * MIB - 1), 2),
            Err(Fallback::Budget)
        );
        assert_eq!(ask(&mut state, Some(0), 3), Err(Fallback::Budget));
        // Nothing is remembered of it: the next frame with room has them.
        assert!(empty(&state.slot));
        assert_eq!(ask(&mut state, Some(TAKE + 512 * MIB), 4), Ok(()));
        assert_eq!(
            ask(&mut state, None, 5),
            Ok(()),
            "not known is no full card"
        );
    }

    #[test]
    fn guides_in_use_stay_on_a_full_card() {
        for headroom in [None, Some(400 * MIB), Some(256 * MIB), Some(256 * MIB - 1), Some(0)] {
            let mut state = ready(SIZE);
            let (verdict, old) = state.admitted(SIZE, TAKE, headroom, 1, Use::Convert);
            assert_eq!(
                (verdict, state.ready(SIZE, 0, Use::Convert), empty(&old), state.generation),
                (Ok(()), true, true, 7),
                "{headroom:?}"
            );
        }
    }

    /// A card the title's world fills: the room falls under what is kept
    /// free and stays there. Ray reconstruction ran before, so it goes on:
    /// behind a load that let the guides go, at another size, and while they
    /// are made.
    #[test]
    fn guides_come_back_on_a_card_that_stays_full() {
        let mut state = State::new();
        assert_eq!(
            state.admitted(SIZE, TAKE, Some(100 * MIB), 1, Use::Convert).0,
            Err(Fallback::Budget),
            "the first ones of the run wait for room"
        );
        let generation = told_to_make(&mut state);
        assert_eq!(state.finish(true, generation, SIZE, 2, Some("first")).0, Ok("first"));
        for headroom in [Some(0), Some(100 * MIB), Some(255 * MIB)] {
            state.release();
            for size in [SIZE, [1920, 1080]] {
                assert_eq!(state.admitted(size, TAKE, headroom, 3, Use::Convert).0, Ok(()), "{headroom:?}");
                let Ok(Begun::Make { generation, .. }) = state.begin(true, size, TAKE) else {
                    panic!("not made at {size:?}, {headroom:?}");
                };
                // Another dispatch meanwhile waits a frame, and lets none go.
                let (verdict, _) = state.admitted(size, TAKE, headroom, 3, Use::Convert);
                assert_eq!(verdict, Err(Fallback::Conversion), "{headroom:?}");
                assert_eq!(state.finish(true, generation, size, 3, Some("again")).0, Ok("again"));
                assert_eq!(state.admitted(size, TAKE, headroom, 4, Use::Convert).0, Ok(()), "{headroom:?}");
            }
        }
    }

    /// Guides a waiting read keeps a conversion out of: a full card is not
    /// asked for a second set beside them, also where there were guides
    /// before, and they stay for the next frame.
    #[test]
    fn a_waiting_read_gets_no_second_set_on_a_full_card() {
        for had in [false, true] {
            for (headroom, verdict) in [
                (Some(TAKE + 512 * MIB), Ok(())),
                (Some(TAKE + 512 * MIB - 1), Err(Fallback::Budget)),
                (Some(0), Err(Fallback::Budget)),
            ] {
                let mut state = ready(SIZE);
                state.had = had;
                let read = state.claim(1, Use::Read);
                let (said, old) = state.admitted(SIZE, TAKE, headroom, 1, Use::ConvertOrClear);
                assert_eq!((said, empty(&old)), (verdict, verdict.is_err()), "{had}, {headroom:?}");
                assert_eq!(empty(&state.slot), verdict.is_ok(), "{had}, {headroom:?}");
                if verdict.is_err() {
                    read.submitted();
                    assert_eq!(state.admitted(SIZE, TAKE, headroom, 2, Use::ConvertOrClear).0, Ok(()));
                }
            }
        }
    }

    #[test]
    fn guides_of_another_size_go_whether_the_new_ones_may_be_made_or_not() {
        for (headroom, verdict) in [
            (Some(TAKE + 512 * MIB), Ok(())),
            (Some(256 * MIB), Err(Fallback::Budget)),
        ] {
            let mut state = ready([1920, 1080]);
            let (said, old) = state.admitted(SIZE, TAKE, headroom, 1, Use::Convert);
            assert_eq!(
                (said, empty(&state.slot), empty(&old)),
                (verdict, true, false),
                "{headroom:?}"
            );
        }
    }

    #[test]
    fn a_failed_making_is_tried_again_after_a_while_or_with_new_room() {
        let enough = Some(TAKE + 512 * MIB);
        let failed = || {
            holding(GuideSlot::Failed {
                size: SIZE,
                at: 100,
                low: false,
            })
        };
        let ask =
            |state: &mut State, headroom, frame| state.admitted(SIZE, TAKE, headroom, frame, Use::Convert).0;
        for headroom in [enough, None] {
            let mut state = failed();
            for frame in [100, 101, 219] {
                assert_eq!(
                    ask(&mut state, headroom, frame),
                    Err(Fallback::Conversion),
                    "frame {frame}"
                );
            }
            assert_eq!(ask(&mut state, headroom, 220), Ok(()), "120 frames on");
        }
        // The card filled up and has room again: at once.
        let mut state = failed();
        assert_eq!(ask(&mut state, Some(0), 101), Err(Fallback::Budget));
        assert_eq!(ask(&mut state, enough, 102), Ok(()));
        // Another size: at once.
        assert_eq!(failed().admitted([1920, 1080], TAKE, enough, 101, Use::Convert).0, Ok(()));
    }

    #[test]
    fn no_guides_converted_before_a_cut_stand_in_after_it() {
        let same: fn(&&str, &&str) -> bool = |a, b| a == b;
        let mut state = ready(SIZE);
        state.converted(&"guides", Some(9), same);
        assert_eq!(
            state.converted_near(SIZE, 10),
            Some("guides"),
            "positive control"
        );
        // A camera cut at frame 10: frame 9's view is another one.
        state.cut(10);
        assert_eq!(
            state.converted_near(SIZE, 10),
            None,
            "converted before the cut"
        );
        assert_eq!(state.converted_near(SIZE, 11), None);
        // Recorded side by side: frame 9's conversion noted after the cut.
        state.converted(&"guides", Some(9), same);
        assert_eq!(
            state.converted_near(SIZE, 10),
            None,
            "noted late, still before the cut"
        );
        // The cut's own frame and later ones stand in again.
        state.converted(&"guides", Some(10), same);
        assert_eq!(state.converted_near(SIZE, 11), Some("guides"));
        // A pre-cut frame cannot borrow guides converted after the cut.
        assert_eq!(state.converted_near(SIZE, 9), None);
        // Written over by one of before the cut: they hold that view.
        state.converted(&"guides", Some(9), same);
        assert_eq!(state.converted_near(SIZE, 11), None);
        state.converted(&"guides", Some(10), same);
        // A cut never moves back.
        state.cut(4);
        assert_eq!(state.converted_near(SIZE, 11), Some("guides"));
        state.cut(12);
        assert_eq!(state.converted_near(SIZE, 12), None);
    }

    #[test]
    fn guides_stand_in_only_near_the_frame_submitted_last_into_them_and_at_their_size() {
        let same: fn(&&str, &&str) -> bool = |a, b| a == b;
        let mut state = ready(SIZE);
        assert_eq!(
            state.converted_near(SIZE, 10),
            None,
            "nothing converted into them yet"
        );
        state.converted(&"other guides", Some(10), same);
        assert_eq!(
            state.converted_near(SIZE, 10),
            None,
            "a conversion into other guides"
        );
        state.converted(&"guides", Some(10), same);
        for frame in [8, 9, 10, 11, 12] {
            assert_eq!(
                state.converted_near(SIZE, frame),
                Some("guides"),
                "frame {frame}"
            );
        }
        for frame in [7, 13] {
            assert_eq!(state.converted_near(SIZE, frame), None, "frame {frame}");
        }
        assert_eq!(state.converted_near([1920, 1080], 10), None, "another size");
        // Submitted last, an earlier frame's is what they hold.
        state.converted(&"guides", Some(13), same);
        assert_eq!(state.converted_near(SIZE, 15), Some("guides"));
        assert_eq!(state.converted_near(SIZE, 10), None);
        state.converted(&"guides", Some(11), same);
        assert_eq!(state.converted_near(SIZE, 15), None, "11 is the last");
        assert_eq!(state.converted_near(SIZE, 10), Some("guides"));
        // Their defaults are no frame's.
        state.converted(&"other guides", None, same);
        assert_eq!(state.converted_near(SIZE, 10), Some("guides"));
        state.converted(&"guides", None, same);
        assert_eq!(state.converted_near(SIZE, 11), None, "their defaults");
        state.converted(&"guides", Some(13), same);

        let _ = state.release();
        assert_eq!(state.converted_near(SIZE, 13), None, "let go");
        let mut state = ready(SIZE);
        state.converted(&"guides", Some(10), same);
        let Ok(Begun::Make { generation, old }) = state.begin(true, [1920, 1080], TAKE) else {
            panic!("guides of another size");
        };
        drop(old);
        let (made, _) = state.finish(true, generation, [1920, 1080], 11, Some("new"));
        assert_eq!(made, Ok("new"));
        assert_eq!(
            state.converted_near([1920, 1080], 11),
            None,
            "made, nothing converted into them yet"
        );
    }

    /// What a read finds when it runs is what the last write submitted ahead
    /// of it left, so none it was recorded beside may be of a far frame.
    #[test]
    fn a_waiting_read_and_a_waiting_write_are_of_frames_that_stand_in_for_each_other() {
        let same: fn(&&str, &&str) -> bool = |a, b| a == b;
        let holding_8 = || {
            let mut state = ready(SIZE);
            state.converted(&"guides", Some(8), same);
            state
        };

        // Frame 10 reads frame 8's; frame 14's conversion is recorded next and
        // would be submitted first. It gets guides of its own.
        let mut state = holding_8();
        let (read, waits) = state.stand_in(SIZE, 10).expect("frame 8's");
        assert!(state.claim_write(&"guides", 14, Use::Convert, same).is_none());
        assert!(!state.ready(SIZE, 14, Use::Convert));
        assert_eq!(state.admitted(SIZE, TAKE, Some(300 * MIB), 14, Use::Convert).0, Err(Fallback::Budget), "no room for others");
        assert_eq!(state.converted_near(SIZE, 10), Some("guides"), "kept for the read");
        let (admitted, old) = state.admitted(SIZE, TAKE, None, 14, Use::Convert);
        assert_eq!(admitted, Ok(()));
        assert!(matches!(old, GuideSlot::Ready { textures: "guides", converted: Some(8), .. }));
        let Ok(Begun::Make { generation, .. }) = state.begin(true, SIZE, TAKE) else { panic!("the read's guides") };
        assert_eq!(state.finish(true, generation, SIZE, 14, Some("new")).0, Ok("new"));
        assert!(state.claim_write(&"guides", 10, Use::Convert, same).is_none(), "let go: nothing is recorded into them");
        let write = state.claim_write(&"new", 14, Use::Convert, same).expect("no read waits for the new ones");
        state.converted(&"new", Some(14), same);
        write.submitted();
        assert_eq!((read, state.converted_near(SIZE, 14)), ("guides", Some("new")));
        drop(waits);

        // The other way round: frame 14's conversion was recorded first and
        // is not submitted yet. Frame 10 goes without.
        let mut state = holding_8();
        let write = state.claim_write(&"guides", 14, Use::Convert, same).expect("no read waits");
        assert!(state.stand_in(SIZE, 10).is_none());
        // Its recording goes and it never runs: they stay frame 8's.
        drop(write);
        assert!(state.stand_in(SIZE, 10).is_some());

        // A read holds a write off until it is submitted, or its recording goes.
        for submitted in [true, false] {
            let mut state = holding_8();
            let (_, waits) = state.stand_in(SIZE, 10).expect("frame 8's");
            assert!(state.claim_write(&"guides", 14, Use::Convert, same).is_none());
            if submitted { waits.submitted() } else { drop(waits) }
            assert!(state.claim_write(&"guides", 14, Use::Convert, same).is_some(), "submitted {submitted}");
        }

        // Near frames share them, in either order.
        let mut state = holding_8();
        let _write = state.claim_write(&"guides", 11, Use::Convert, same).expect("no read waits");
        let _read = state.stand_in(SIZE, 10).expect("frames 8 and 11 both stand in");
        assert!(state.claim_write(&"guides", 12, Use::Convert, same).is_some());

        // Near, but one that may write the defaults: never beside a read,
        // whichever is recorded first. It gets guides of its own.
        let mut state = holding_8();
        let write = state.claim_write(&"guides", 9, Use::ConvertOrClear, same).expect("no read waits");
        assert!(state.stand_in(SIZE, 10).is_none(), "it could write the defaults ahead of the read");
        write.submitted();
        let (_, waits) = state.stand_in(SIZE, 10).expect("what it wrote is known");
        assert!(state.claim_write(&"guides", 9, Use::ConvertOrClear, same).is_none());
        assert!(!state.ready(SIZE, 9, Use::ConvertOrClear) && state.ready(SIZE, 9, Use::Convert));
        assert_eq!(state.admitted(SIZE, TAKE, Some(300 * MIB), 9, Use::ConvertOrClear).0, Err(Fallback::Budget));
        let (admitted, old) = state.admitted(SIZE, TAKE, None, 9, Use::ConvertOrClear);
        assert_eq!(admitted, Ok(()));
        assert!(matches!(old, GuideSlot::Ready { textures: "guides", .. }), "left to the read");
        drop(waits);

        // Near, but a camera cut lies between them.
        let mut state = ready(SIZE);
        state.cut(10);
        state.converted(&"guides", Some(10), same);
        let _late = state.claim_write(&"guides", 9, Use::Convert, same).expect("no read waits");
        assert!(state.stand_in(SIZE, 11).is_none(), "frame 9 shows the view before the cut");
    }

    #[test]
    fn guides_made_are_kept_for_the_next_pass_and_a_failure_is_remembered() {
        let mut state = ready([1920, 1080]);
        let Ok(Begun::Make { generation, old }) = state.begin(true, SIZE, TAKE) else {
            panic!("guides of another size");
        };
        assert!(!empty(&old), "given to the caller to drop");
        let (made, unwanted) = state.finish(true, generation, SIZE, 5, Some("new"));
        assert_eq!((made, unwanted), (Ok("new"), None));
        assert!(matches!(
            state.begin(true, SIZE, TAKE),
            Ok(Begun::Kept("new"))
        ));

        let mut state = State::new();
        let generation = told_to_make(&mut state);
        let (made, unwanted) = state.finish(true, generation, SIZE, 5, None);
        assert_eq!((made, unwanted), (Err(Fallback::Conversion), None));
        assert!(matches!(
            state.slot,
            GuideSlot::Failed {
                size: SIZE,
                at: 5,
                low: false
            }
        ));
    }

    #[test]
    fn guides_let_go_while_they_are_made_are_not_kept() {
        for made in [Some("late"), None] {
            let mut state = State::new();
            let generation = told_to_make(&mut state);
            state.release();
            assert_eq!(
                state.finish(true, generation, SIZE, 5, made),
                (Err(Fallback::Stopped), made),
                "given to the caller to drop"
            );
            assert!(empty(&state.slot));
            // Nor do they take the place of those made since.
            let generation_since = told_to_make(&mut state);
            assert_eq!(
                state.finish(true, generation, SIZE, 5, made).0,
                Err(Fallback::Stopped)
            );
            let (since, _) = state.finish(true, generation_since, SIZE, 5, Some("since"));
            assert_eq!(since, Ok("since"));
        }
    }

    #[test]
    fn guides_turned_off_while_they_are_made_are_not_kept() {
        let mut state = State::new();
        let generation = told_to_make(&mut state);
        assert_eq!(
            state.finish(false, generation, SIZE, 5, Some("late")),
            (Err(Fallback::Stopped), Some("late"))
        );
        assert!(empty(&state.slot), "no making is left under way");
        assert!(matches!(
            state.begin(false, SIZE, TAKE),
            Err(Fallback::Stopped)
        ));
        assert!(empty(&state.slot));
        told_to_make(&mut state);
    }

    #[test]
    fn guides_the_card_has_no_room_for_while_they_are_made_are_not_kept() {
        let mut state = State::new();
        let generation = told_to_make(&mut state);
        // Room for them and what is kept free besides: they go on.
        for headroom in [None, Some(TAKE + 256 * MIB)] {
            let (verdict, _) = state.admitted(SIZE, TAKE, headroom, 6, Use::Convert);
            assert_eq!(verdict, Err(Fallback::Conversion), "{headroom:?}");
        }
        assert_eq!(state.generation, generation);
        let (verdict, _) = state.admitted(SIZE, TAKE, Some(TAKE + 256 * MIB - 1), 6, Use::Convert);
        assert_eq!(verdict, Err(Fallback::Budget));
        assert_eq!(
            state.finish(true, generation, SIZE, 5, Some("late")),
            (Err(Fallback::Stopped), Some("late"))
        );
        assert!(empty(&state.slot));
    }

    #[test]
    fn two_passes_without_guides_make_one_set() {
        let mut state = State::new();
        let generation = told_to_make(&mut state);
        for render in [SIZE, [1920, 1080]] {
            assert!(matches!(
                state.begin(true, render, TAKE),
                Err(Fallback::Conversion)
            ));
            let (verdict, _) = state.admitted(render, TAKE, None, 5, Use::Convert);
            assert_eq!(verdict, Err(Fallback::Conversion));
        }
        // The first one's are kept, for both from then on.
        let (made, _) = state.finish(true, generation, SIZE, 5, Some("one"));
        assert_eq!(made, Ok("one"));
        assert!(matches!(
            state.begin(true, SIZE, TAKE),
            Ok(Begun::Kept("one"))
        ));
    }

    /// Barriers of no texture, told apart by the layout they come from.
    fn pair(layout: u32) -> [Texture; 2] {
        crate::barriers::compute_read_raw(std::ptr::null_mut(), WHOLE, layout)
            .expect("a readable layout")
    }

    #[test]
    fn a_host_texture_is_moved_once_however_many_targets_it_stands_for() {
        // Layouts: render target 2, unordered access 3, shader resource 6.
        let froms = |b: &Brackets| b.side(0).map(|t| t.layout).collect::<Vec<_>>();
        let backs = |b: &Brackets| b.side(1).map(|t| t.layout).collect::<Vec<_>>();
        let mut apart = Brackets::default();
        for (host, layout) in [(1, 2), (2, 3), (3, 6)] {
            apart.add_pair(host, pair(layout)).unwrap();
        }
        assert_eq!(froms(&apart), [[2, 6], [3, 6], [6, 6]]);
        assert_eq!(
            backs(&apart),
            [[6, 2], [6, 3], [6, 6]],
            "each back where it was"
        );
        let mut shared = Brackets::default();
        for (host, layout) in [(1, 2), (2, 3), (1, 2)] {
            shared.add_pair(host, pair(layout)).unwrap();
        }
        assert_eq!(froms(&shared), [[2, 6], [3, 6]]);
        assert_eq!(backs(&shared), [[6, 2], [6, 3]]);
        let mut one = Brackets::default();
        for _ in 0..3 {
            one.add_pair(7, pair(2)).unwrap();
        }
        assert_eq!((froms(&one), backs(&one)), (vec![[2, 6]], vec![[6, 2]]));
    }

    #[test]
    fn an_encoded_albedo_is_decoded_as_an_srgb_view_decodes_it() {
        assert!(
            SOURCE.contains(
                "return c <= 0.04045 ? c / 12.92 : pow(max(c + 0.055, 0.0) / 1.055, 2.4);"
            )
        );
        assert!(
            SOURCE.contains("(flags & DECODE_SRGB) != 0 ? srgb_to_linear(albedo.rgb) : albedo.rgb")
        );
        assert_eq!(constants([1, 1], None, true).flags, 1);
        assert_eq!(constants([1, 1], None, false).flags, 0);
    }

    #[test]
    fn a_pass_that_clears_is_told_so_by_a_bit_of_its_own_and_reads_nothing() {
        // The shader's bits are the constants'.
        for (name, bit) in [("DECODE_SRGB", DECODE_SRGB), ("CLEAR_ONLY", CLEAR_ONLY)] {
            assert_eq!(bit.count_ones(), 1, "{name}");
            let line = format!("static const uint {name} = {bit};");
            assert!(SOURCE.contains(&line), "{line}");
        }
        assert_eq!(DECODE_SRGB & CLEAR_ONLY, 0);
        let c = clear_constants([1920, 1080]);
        assert_eq!(
            (c.width, c.height, c.has_camera, c.flags),
            (1920, 1080, 0, 2)
        );
        for decode_srgb in [false, true] {
            assert_eq!(constants([1, 1], None, decode_srgb).flags & CLEAR_ONLY, 0);
        }
        // Left before the first read.
        let body = &SOURCE[SOURCE.find("void main(").expect("the entry")..];
        let leaves = body.find("(flags & CLEAR_ONLY) != 0").expect("the check");
        assert!(leaves < body.find(".Load(").expect("a read"));
    }

    #[test]
    fn constants_packs_camera_basis_and_scales_when_present() {
        let camera = Camera {
            right: [1.0, 2.0, 3.0],
            up: [4.0, 5.0, 6.0],
            back: [7.0, 8.0, 9.0],
            scale: [1.5, 2.5],
        };
        let c = constants([1920, 1080], Some(camera), false);
        assert_eq!(
            c,
            Constants {
                width: 1920,
                height: 1080,
                nov: NOV_WITHOUT_CAMERA,
                has_camera: 1,
                right: [1.0, 2.0, 3.0],
                scale_x: 1.5,
                up: [4.0, 5.0, 6.0],
                scale_y: 2.5,
                back: [7.0, 8.0, 9.0],
                flags: 0,
            }
        );
        let none = constants([640, 360], None, false);
        assert_eq!(
            (none.width, none.height, none.has_camera, none.nov),
            (640, 360, 0, NOV_WITHOUT_CAMERA)
        );
        assert_eq!(
            (none.right, none.up, none.back),
            ([0.0; 3], [0.0; 3], [0.0; 3])
        );
    }
}
