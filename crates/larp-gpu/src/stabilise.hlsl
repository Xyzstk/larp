// stabilise.hlsl - the stabiliser of DLSS super resolution's picture (crate::stabilise): a notch of period-2
// patterns in luma at native size, then a selective temporal filter, both in a tone-mapped YCoCg space. Compiled
// by D3DCompile (cs_5_1) with the defines crate::stabilise puts ahead of this source (NOTCH_LOW, NOTCH_HIGH,
// NOTCH_FLOOR, FLICKER_FLOOR, ...): the thresholds have one source, the Rust module.
//
// Motion vectors: the title's, in pixels of their grid (render size, or output size with the display-resolution
// flag) after the dispatch's scale, pointing from this frame to the last: last(p + m(p)) = this(p). So the last
// frame's UV is uv + m * scale / grid, which the module hands over as `mv_to_uv`.

cbuffer Constants : register(b0)
{
    uint2 size;        // the output, pixels
    uint2 mv_size;     // the motion vectors' grid, pixels
    float2 mv_to_uv;   // a motion vector as the title writes it to an offset in UV: scale / grid
    float notch;       // the notch's strength, 0 (off) to 1
    float temporal;    // the temporal part's strength, 0 (off) to 1
    uint flags;
};

static const uint HISTORY = 1;  // the history holds the last frame at this output
static const uint HDR = 2;      // linear HDR output, not clamped to 1
static const uint STRONG = 4;   // the looser thresholds (STRONG_NOTCH_*, STRONG_FLICKER_BIAS)

#define TILE 16
#define APRON 4                       // the notch's reach (3) and the neighbourhood's (1)
#define RAW (TILE + 2 * APRON)        // 24: the tile with both
#define NOTCHED (TILE + 2)            // 18: the tile and its ring of neighbours, notched
#define THREADS (TILE * TILE)

// The binomial window of the notch, 7 taps, summing to 1.
static const float L[7] = { 1.0 / 64.0, 6.0 / 64.0, 15.0 / 64.0, 20.0 / 64.0, 15.0 / 64.0, 6.0 / 64.0, 1.0 / 64.0 };

Texture2D<float4> current : register(t0);    // a copy of DLSS's output
Texture2D<float4> history_in : register(t1); // tone-mapped YCoCg, the flicker estimate in alpha
Texture2D<float4> vectors : register(t2);
RWTexture2D<float4> output : register(u0);
RWTexture2D<float4> history_out : register(u1);
SamplerState linear_clamp : register(s0);

groupshared float gs_y[RAW * RAW];
groupshared float gs_co[RAW * RAW];
groupshared float gs_cg[RAW * RAW];
// The notch's horizontal sums of each raw row, for the NOTCHED columns: the low-pass, the alternating sum and the
// low-pass of the squares.
groupshared float gs_a[RAW * NOTCHED];
groupshared float gs_b[RAW * NOTCHED];
groupshared float gs_a2[RAW * NOTCHED];
// Notched luma and the notch's weight, for the tile and its ring.
groupshared float gs_yn[NOTCHED * NOTCHED];
groupshared float gs_k[NOTCHED * NOTCHED];

float max3(float3 c) { return max(c.r, max(c.g, c.b)); }

// Karis's tone map, c / (1 + max(c)), exactly invertible below.
float3 tonemap(float3 c)
{
    c = clamp(c, 0.0, 65504.0);
    return c / (1.0 + max3(c));
}

float3 untonemap(float3 t)
{
    t = max(t, 0.0);
    return t / max(1.0 - max3(t), 1.0 / 65504.0);
}

float3 to_ycocg(float3 c)
{
    return float3(dot(c, float3(0.25, 0.5, 0.25)), dot(c, float3(0.5, 0.0, -0.5)), dot(c, float3(-0.25, 0.5, -0.25)));
}

float3 to_rgb(float3 c)
{
    float t = c.x - c.z;
    return float3(t + c.y, c.x + c.z, t - c.y);
}

// The sign of tap k of the window in an alternating sum: + at the centre (k = 3).
float alternate(int k) { return (k & 1) != 0 ? 1.0 : -1.0; }

// The history at `uv` by Catmull-Rom in five bilinear taps (the four corner taps left out), normalised.
float4 history_at(float2 uv)
{
    float2 at = uv * float2(size);
    float2 t1 = floor(at - 0.5) + 0.5;
    float2 f = at - t1;
    float2 w0 = f * (-0.5 + f * (1.0 - 0.5 * f));
    float2 w1 = 1.0 + f * f * (-2.5 + 1.5 * f);
    float2 w2 = f * (0.5 + f * (2.0 - 1.5 * f));
    float2 w3 = f * f * (-0.5 + 0.5 * f);
    float2 w12 = w1 + w2;
    float2 inv = 1.0 / float2(size);
    float2 p0 = (t1 - 1.0) * inv;
    float2 p3 = (t1 + 2.0) * inv;
    float2 p12 = (t1 + w2 / w12) * inv;
    float4 sum = history_in.SampleLevel(linear_clamp, float2(p12.x, p0.y), 0) * (w12.x * w0.y);
    sum += history_in.SampleLevel(linear_clamp, float2(p0.x, p12.y), 0) * (w0.x * w12.y);
    sum += history_in.SampleLevel(linear_clamp, float2(p12.x, p12.y), 0) * (w12.x * w12.y);
    sum += history_in.SampleLevel(linear_clamp, float2(p3.x, p12.y), 0) * (w3.x * w12.y);
    sum += history_in.SampleLevel(linear_clamp, float2(p12.x, p3.y), 0) * (w12.x * w3.y);
    float weight = w12.x * w0.y + w0.x * w12.y + w12.x * w12.y + w3.x * w12.y + w12.x * w3.y;
    return sum / weight;
}

// `h` moved toward the box's centre until it lies inside the box.
float3 clip_to_box(float3 h, float3 lo, float3 hi)
{
    float3 centre = 0.5 * (lo + hi);
    float3 extent = 0.5 * (hi - lo) + 1e-6;
    float3 d = h - centre;
    float3 unit = abs(d / extent);
    float most = max3(unit);
    return most > 1.0 ? centre + d / most : h;
}

[numthreads(TILE, TILE, 1)]
void main(uint3 group : SV_GroupID, uint3 local : SV_GroupThreadID, uint index : SV_GroupIndex)
{
    const int2 origin = int2(group.xy * TILE) - APRON;
    const int2 last = int2(size) - 1;
    uint i;
    for (i = index; i < RAW * RAW; i += THREADS)
    {
        int2 q = clamp(origin + int2(i % RAW, i / RAW), int2(0, 0), last);
        float3 c = to_ycocg(tonemap(current.Load(int3(q, 0)).rgb));
        gs_y[i] = c.x;
        gs_co[i] = c.y;
        gs_cg[i] = c.z;
    }
    GroupMemoryBarrierWithGroupSync();

    const bool notching = notch > 0.0;
    const bool strong = (flags & STRONG) != 0;
    const float notch_low = strong ? STRONG_NOTCH_LOW : NOTCH_LOW;
    const float notch_high = strong ? STRONG_NOTCH_HIGH : NOTCH_HIGH;
    if (notching)
    {
        // Horizontal sums of every raw row, at raw columns 3 to 20 (notched columns 0 to 17).
        for (i = index; i < RAW * NOTCHED; i += THREADS)
        {
            uint row = i / NOTCHED;
            uint col = i % NOTCHED;
            float a = 0.0, b = 0.0, a2 = 0.0;
            [unroll] for (int k = 0; k < 7; k++)
            {
                float y = gs_y[row * RAW + col + k];
                a += L[k] * y;
                a2 += L[k] * y * y;
                b += alternate(k) * L[k] * y;
            }
            gs_a[i] = a;
            gs_b[i] = b;
            gs_a2[i] = a2;
        }
        GroupMemoryBarrierWithGroupSync();
    }
    for (i = index; i < NOTCHED * NOTCHED; i += THREADS)
    {
        uint row = i / NOTCHED;
        uint col = i % NOTCHED;
        float y = gs_y[(row + 3) * RAW + col + 3];
        float k = 0.0;
        if (notching)
        {
            // The window's low-pass, its moments, and the period-2 parts along x, y and the diagonal.
            float lp = 0.0, m2 = 0.0, nh = 0.0, nv = 0.0, nd = 0.0;
            [unroll] for (int j = 0; j < 7; j++)
            {
                uint at = (row + j) * NOTCHED + col;
                float w = L[j];
                float s = alternate(j) * w;
                lp += w * gs_a[at];
                m2 += w * gs_a2[at];
                nh += w * gs_b[at];
                nv += s * gs_a[at];
                nd += s * gs_b[at];
            }
            float variance = max(m2 - lp * lp, 0.0);
            float coherence = (nh * nh + nv * nv + nd * nd) / (variance + NOTCH_FLOOR);
            k = notch * smoothstep(notch_low, notch_high, coherence);
            y -= k * (nh + nv + nd);
        }
        gs_yn[i] = y;
        gs_k[i] = k;
    }
    GroupMemoryBarrierWithGroupSync();

    const uint2 p = group.xy * TILE + local.xy;
    if (any(p >= size))
    {
        return;
    }
    const uint centre = (local.y + 1) * NOTCHED + local.x + 1;
    const uint raw_centre = (local.y + APRON) * RAW + local.x + APRON;
    const float3 c = float3(gs_yn[centre], gs_co[raw_centre], gs_cg[raw_centre]);
    const float gate = gs_k[centre];

    float3 result = c;
    float alpha = 1.0;
    float flicker = 0.0;
    if ((flags & HISTORY) != 0 && temporal > 0.0)
    {
        // The neighbourhood of notched colours: the box the history is clipped to.
        float3 m1 = 0.0, m2 = 0.0, lo = c, hi = c;
        [unroll] for (int dy = -1; dy <= 1; dy++)
        {
            [unroll] for (int dx = -1; dx <= 1; dx++)
            {
                uint n = (local.y + 1 + dy) * NOTCHED + local.x + 1 + dx;
                uint r = (local.y + APRON + dy) * RAW + local.x + APRON + dx;
                float3 s = float3(gs_yn[n], gs_co[r], gs_cg[r]);
                m1 += s;
                m2 += s * s;
                lo = min(lo, s);
                hi = max(hi, s);
            }
        }
        m1 /= 9.0;
        const float3 sigma = sqrt(max(m2 / 9.0 - m1 * m1, 0.0));
        const float3 box_lo = max(lo, m1 - sigma);
        const float3 box_hi = min(hi, m1 + sigma);

        // This pixel's motion vector, and how far its neighbours' differ (a disocclusion where they part).
        const int2 grid_last = int2(mv_size) - 1;
        const int2 g = min(int2((float2(p) + 0.5) * float2(mv_size) / float2(size)), grid_last);
        const float2 to_pixels = mv_to_uv * float2(size);
        const float2 mv = vectors.Load(int3(g, 0)).xy;
        float spread = 0.0;
        [unroll] for (int vy = -1; vy <= 1; vy++)
        {
            [unroll] for (int vx = -1; vx <= 1; vx++)
            {
                int2 q = clamp(g + int2(vx, vy), int2(0, 0), grid_last);
                spread = max(spread, length((vectors.Load(int3(q, 0)).xy - mv) * to_pixels));
            }
        }
        const float2 uv = (float2(p) + 0.5) / float2(size);
        const float2 prev = uv + mv * mv_to_uv;
        // (Also false for a vector that is not finite.)
        if (all(prev >= 0.0) && all(prev <= 1.0))
        {
            const float4 h = history_at(prev);
            // isfinite rather than isnan and isinf: Wine's compiler (vkd3d-shader) has no isnan.
            if (all(isfinite(h)))
            {
                const float motion = length(mv * to_pixels);
                const float d = c.x - h.x;
                // The flicker estimate follows still pixels; on moving ones it fades.
                const float still_pixels = strong ? STRONG_STILL_PIXELS : STILL_PIXELS;
                const float motion_pixels = strong ? STRONG_MOTION_PIXELS : MOTION_PIXELS;
                flicker = motion < still_pixels ?lerp(max(h.a, 0.0), d * d, FLICKER_RATE) : max(h.a, 0.0) * FLICKER_FADE;
                const float bias = strong ? STRONG_FLICKER_BIAS : FLICKER_BIAS;
                const float flickers = saturate(flicker / (sigma.x * sigma.x + FLICKER_FLOOR) - bias);
                alpha = lerp(1.0, LEAST_ALPHA, saturate(max(2.0 * gate, flickers)) * temporal);
                alpha = max(alpha, saturate(motion / motion_pixels));
                alpha = max(alpha, saturate((spread - SPREAD_START) / SPREAD_RANGE));
                result = lerp(clip_to_box(h.rgb, box_lo, box_hi), c, alpha);
            }
        }
    }
    history_out[p] = float4(result, flicker);
    // Where neither part changed the pixel, DLSS's own stays, bit for bit.
    if (alpha < 1.0 || gate > 0.0)
    {
        float3 rgb = untonemap(to_rgb(result));
        if ((flags & HDR) == 0)
        {
            rgb = min(rgb, 1.0);
        }
        output[p] = float4(rgb, current.Load(int3(p, 0)).a);
    }
}
