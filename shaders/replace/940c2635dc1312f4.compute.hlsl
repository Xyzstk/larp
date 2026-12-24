#include "fast_math.hlsli"

// Final gather with material-dependent probe scattering.
#include "view_heap_layout.hlsli"
// Final gather. The tile list is addressed by the group including the host's
// split-dispatch base. One group covers 8 x 4 pixels in either tiling mode.

cbuffer UserData : register(b0, space0) { uint4 ud[2]; }
ByteAddressBuffer tables : register(t252, space1);
ByteAddressBuffer shifts : register(t253, space1);
SamplerState linearClamp : register(s0);
SamplerState linearBorder : register(s1);

// User dwords 4 and 5 address the scene and pass tables in bytes. Cache only
// group-uniform descriptor entries. Probe, material and texel indices vary by lane.
static uint2 tableBase;
static uint gatherEntry, frameEntry, viewEntry, worldEntry, probeEntry, exposureEntry;
static uint viewBias, worldBias, probeBias, exposureBias;
uint scene(uint offset) { return tables.Load(((tableBase.x + offset) >> 5) << 2); }
uint pass(uint offset) { return tables.Load(((tableBase.y + offset) >> 5) << 2); }
uint slot(uint e) { return min(e & 0xcfffffffu, NULL_SLOT); }

Texture2D<float4> image(uint e)
{
    Texture2D<float4> t = ResourceDescriptorHeap[slot(e)];
    return t;
}
Texture2D<uint4> flags(uint e)
{
    Texture2D<uint4> t = ResourceDescriptorHeap[slot(e)];
    return t;
}
// pass(0) is R16_UINT. The tile list, scattered light and noise are R32_UINT.
uint word(uint e, uint i)
{
    Buffer<uint> b = ResourceDescriptorHeap[slot(e)];
    return b.Load(min(i, 134217727u));
}
void writePixel(uint offset, uint2 p, float4 value)
{
    RWTexture2D<float4> t = ResourceDescriptorHeap[slot(pass(offset))];
    LARP_PRECISE float4 outputValue = value;
    t[p] = outputValue;
}

// A negative entry addresses the common heap view in 16-byte units,
// with bits 28 and 29 selecting the dword within that unit. Constant
// rows (row below) are already aligned. Other views use the shift SRV.
ByteAddressBuffer raw(uint e)
{
    ByteAddressBuffer b =
        ResourceDescriptorHeap[min(int(e) < 0 ? HEAP_VIEW_SLOT : (e & 0x0fffffffu), NULL_SLOT)];
    return b;
}

uint base(uint e)
{
    return int(e) < 0 ? ((e << 4) | ((e >> 26) & 12)) : shifts.Load(min(e & 0xcfffffffu, 2097151u) << 2);
}

// The indexed loads have an overflow fallback and a byte limit. Fixed
// offsets below simply add the view bias, as in the translated loads.
uint indexed(uint bias, uint offset)
{
    uint address = bias + offset;
    return min(address < bias ? offset : address, 2147483584u);
}
uint4 row(uint e, uint offset) { return raw(e).Load4((int(e) < 0 ? e << 4 : 0) + offset); }
float4 settings(uint offset) { return asfloat(row(gatherEntry, offset)); }
float4 frame(uint offset) { return asfloat(row(frameEntry, offset)); }
float4 params(uint offset) { return asfloat(raw(viewEntry).Load4(viewBias + offset)); }
float4 world(uint offset) { return asfloat(raw(worldEntry).Load4(worldBias + offset)); }
float param(uint offset) { return asfloat(raw(viewEntry).Load(viewBias + offset)); }
uint worldWord(uint offset) { return raw(worldEntry).Load(worldBias + offset); }
float exposure(uint offset) { return asfloat(raw(exposureEntry).Load(exposureBias + offset)); }

// Legacy multiplies return positive zero even for 0 * infinity. Keep the
// separately rounded operations and the explicit mad order throughout.
#ifdef LARP_FAST_REPLACE
float product(float a, float b) { return LARP_LEGACY_MUL(a, b); }
#else
precise float product(float a, float b) { return a == 0 || b == 0 ? 0 : a * b; }
#endif
LARP_PRECISE float2 product2(float2 a, float2 b) { return float2(product(a.x, b.x), product(a.y, b.y)); }
LARP_PRECISE float3 product3(float3 a, float3 b) { return float3(product2(a.xy, b.xy), product(a.z, b.z)); }
#ifdef LARP_FAST_REPLACE
// Permit reassociation of the three components in relaxed builds.
float norm2(float3 v) { return dot(v, v); }
float inner(float3 a, float3 b) { return dot(a, b); }
#else
LARP_PRECISE float norm2(float3 v) { return mad(v.z, v.z, mad(v.x, v.x, v.y * v.y)); }
LARP_PRECISE float inner(float3 a, float3 b) { return mad(a.z, b.z, mad(a.x, b.x, product(a.y, b.y))); }
#endif
LARP_PRECISE float3 unit(float3 v) { return product3(v, rsqrt(norm2(v))); }
LARP_PRECISE float3 unpackBytes(uint w) { return float3((w >> uint3(0, 8, 16)) & 255); }

LARP_PRECISE float3 normal(float3 rgb)
{
    uint3 b = uint3(product3(255, rgb));
    uint lo = b.x | (b.y << 8);
    uint hi = (lo | (b.z << 16)) >> 12;
    LARP_PRECISE float2 xy = mad(float2(uint2(lo, hi) & 4095), 0.0004884005175f, -1.0f);
    LARP_PRECISE float z = (1 - abs(xy.x)) - abs(xy.y);
    LARP_PRECISE float t = saturate(-z);
    return unit(float3(select(xy >= 0, -t.xx, t.xx) + xy, z));
}

struct Camera
{
    float2 depth;
    float4 size;
    float3 axisX, axisY, origin;
    float2 stepXY;
};
Camera camera()
{
    uint e = pass(96), b = base(e);
    LARP_PRECISE float4 a = asfloat(raw(e).Load4(b + 8));
    LARP_PRECISE float4 c = asfloat(raw(e).Load4(b + 24));
    LARP_PRECISE float3 d = asfloat(raw(e).Load4(b + 40)).xyz;
    Camera cam;
    cam.size = asfloat(raw(e).Load4(b + 68));
    cam.depth = a.xy;
    cam.axisX = float3(a.z, c.y, d.x);
    cam.axisY = float3(a.w, c.z, d.y);
    cam.origin = float3(c.x, c.w, d.z);
    LARP_PRECISE float2 stepXY = cam.size.zw + cam.size.zw;
#ifdef LARP_FAST_REPLACE
    // Camera rows are uniform across the group.
    cam.stepXY = float2(stepXY.x, -stepXY.y);
#else
    cam.stepXY = float2(stepXY.x, -asfloat(WaveReadLaneFirst(asuint(stepXY.y))));
#endif
    return cam;
}

LARP_PRECISE float3 ray(Camera cam, float2 ndc)
{
    return mad(cam.axisX, ndc.x, mad(cam.axisY, ndc.y, cam.origin));
}
LARP_PRECISE float2 project(Camera cam, uint2 p) { return mad(cam.stepXY, float2(p) + 0.5f, float2(-1, 1)); }
LARP_PRECISE float depthAt(Camera cam, uint2 p)
{
    float z;
    if ((asuint(settings(320).y) & 1) != 0)
        z = abs(image(scene(3008))[p].x);
    else
        z = image(scene(2752))[p].x;
    return product(cam.depth.x, 1 / ((cam.depth.y + 1) - z));
}

LARP_PRECISE float3 probeNormal(uint bits) { return mad(unpackBytes(bits), 0.007843137719f, -1.0f); }
uint2 probePixel(uint bits) { return uint2(bits, bits >> 13) & 8191; }
LARP_PRECISE float randomKey(uint x)
{
    x = (x & 0xffffff) * 12616645u + 1013904223u;
    x = ((x ^ (x >> 12)) & 0xffffff) * 12616645u + 1289706101u;
    x = ((x ^ (x >> 12)) & 0xffffff) * 12616645u + 1640531513u;
    return float((x & 0xffffff) ^ (x >> 12)) * 5.960464477539063e-8f;
}

struct Samples
{
    uint4 indices;
    float4 weights;
    uint closest, chosen;
    float best, total;
};

// Ties retain the first minimum. The comparison key and the value stored
// in the reservoir differ: the latter is the unmodified weight.
void consider(inout Samples s, uint i, uint seed, float weight, float score)
{
    if (score > s.best)
        s.closest = i;
    s.best = max(score, s.best);
    if (weight > 0)
    {
        LARP_PRECISE float total = weight + s.total;
        s.total = total;
        LARP_PRECISE float u = randomKey(i + seed);
        if (u < product(weight, 1 / total))
            s.chosen = i;
        LARP_PRECISE float key = exp2(product(log2(u), 1 / weight));
        uint k = s.weights.y < s.weights.x ? 1 : 0;
        float smallest = k == 1 ? s.weights.y : s.weights.x;
        if (s.weights.z < smallest)
        {
            k = 2;
            smallest = s.weights.z;
        }
        if (s.weights.w < smallest)
        {
            k = 3;
            smallest = s.weights.w;
        }
        bool4 replace = (k == uint4(0, 1, 2, 3)) & (key > smallest);
        s.indices = select(replace, i.xxxx, s.indices);
        s.weights = select(replace, weight.xxxx, s.weights);
    }
}

LARP_PRECISE float planeDistance(float3 p, float3 n, float bias, float invZ)
{
    LARP_PRECISE float delta = mad(p.x, n.x, mad(p.y, n.y, mad(p.z, n.z, bias)));
    return product(abs(delta), invZ);
}

Samples gather(Camera cam, uint3 grid, float2 pixel, float3 n, float z, float3 pos, float3 noise)
{
    LARP_PRECISE float bias = mad(-pos.z, n.z, -mad(pos.x, n.x, product(pos.y, n.y)));
    LARP_PRECISE float invZ = 1 / z;
    LARP_PRECISE float2 jitter = settings(96).z * ((noise.xy * 2) - 1);
    uint2 q = uint2(float(grid.z) * jitter + pixel);
    LARP_PRECISE float3 nearby = product3(depthAt(cam, q), ray(cam, project(cam, q)));
    LARP_PRECISE float distance = planeDistance(nearby, n, bias, invZ);
    LARP_PRECISE float scale = mad(exp2(product(-10000, distance * distance)), 0.75f, 0.25f);
    LARP_PRECISE float2 center = mad(scale, jitter, product2(pixel, 1 / float(grid.z)));
    Samples s = (Samples)0;
    s.closest = s.chosen = 0xffffffffu;
    s.indices = 0xffffffffu;
    int layers = min(4096, asint(settings(496).y));
    uint e = probeEntry;
    // Visit (0,0), (0,1), (1,0), (1,1) in order. If no weight survived, try
    // the X then Y axial neighbours, stopping after the first success.
    [loop] for (uint tap = 0; tap < 6; ++tap)
    {
        int2 cell;
        if (tap < 4)
        {
            cell = int2(center - 0.5f) + int2(tap >> 1, tap & 1);
        }
        else
        {
            if (s.total != 0)
                break;
            LARP_PRECISE float2 direction = (0.5f - center) + floor(center);
            cell = int2(center);
            if (tap == 4)
                cell.x += int(direction.x > 0) - int(direction.x < 0);
            else
                cell.y += int(direction.y > 0) - int(direction.y < 0);
        }
        // Signed median, including a zero extent.
        cell = max(min(cell, 0), min(max(cell, 0), asint(grid.xy - 1)));
        uint first = grid.x * uint(cell.y) + uint(cell.x);
        [loop] for (int layer = 0; layer < layers; ++layer)
        {
            uint i = first + uint(layer) * grid.x * grid.y;
            uint3 probe = raw(e).Load3(indexed(probeBias, i * 12));
            LARP_PRECISE float depth = asfloat(probe.y);
            if (depth < 0)
                break;
            LARP_PRECISE float2 uv = product2(cam.size.zw, float2(probePixel(probe.x)) + 0.5f);
            LARP_PRECISE float3 dir = ray(cam, mad(uv, float2(2, -2), float2(-1, 1)));
            LARP_PRECISE float2 d = abs(mad(float2(grid.xy), uv, -center));
            LARP_PRECISE float plane = planeDistance(product3(dir, depth), n, bias, invZ);
            LARP_PRECISE float facing = max(0, inner(unit(probeNormal(probe.z)), n));
            LARP_PRECISE float dz = abs(depth - z);
            LARP_PRECISE float score = product(max(0.5f, facing), 1 / (dz + 1));
            LARP_PRECISE float spatial = exp2(product(-2.885390043f, mad(d.x, d.x, d.y * d.y)));
            LARP_PRECISE float falloff = exp2(product(-500000, plane * plane));
            LARP_PRECISE float fade = saturate(product(1.333333373f, -product(dz, 1 / max(1e-5f, z))) + 1);
            LARP_PRECISE float w = product(product(product(facing * facing, spatial), falloff), fade);
            consider(s, i, asuint(noise.z), w, score);
            if (int(probe.x) >= 0)
                break;
        }
    }
    return s;
}

LARP_PRECISE float4 bentNormal(uint2 p, float3 n)
{
    Texture2D<float4> t = image(scene(3200));
    LARP_PRECISE float3 c = mad(t[p].xyz, 2, -1);
    LARP_PRECISE float4 sum = float4(c, sqrt(norm2(c)));
    LARP_PRECISE float weight = 1;
    const int2 delta[4] = {int2(1, 0), int2(-1, 0), int2(0, 1), int2(0, -1)};
    [unroll] for (int i = 0; i < 4; ++i)
    {
        LARP_PRECISE float3 v = mad(t[p + uint2(delta[i])].xyz, 2, -1);
        LARP_PRECISE float flip = inner(n, v) > 0 ? 1 : 0;
        weight = mad(0.8f, flip, weight);
        sum = mad(0.8f * flip, float4(v, sqrt(norm2(v))), sum);
    }
    LARP_PRECISE float inv = 1 / weight;
    LARP_PRECISE float3 mean = product3(sum.xyz, inv);
#ifdef LARP_FAST_REPLACE
    float mean2 = dot(mean, mean);
    float3 bent = mean2 > 0 ? mean * (product(sum.w, inv) * rsqrt(mean2)) : 0;
    return float4(bent, sqrt(dot(bent, bent)));
#else
    LARP_PRECISE float3 bent = product3(product3(product(sum.w, inv), mean), rsqrt(norm2(mean)));
    return float4(bent, sqrt(norm2(bent)));
#endif
}

// Specialize the 32 material IDs by the final flag test. At least one of
// bits 3, 4 and 18 must be set, and bits 10, 11 and 13 must all be clear.
// The screen bitset is read only with bit 10 or 13 set, and the subsequent
// flag clear affects only bit 11. Thus the bitset cannot affect any output.
struct Scatter
{
    bool active;
    LARP_PRECISE float amount;
    LARP_PRECISE float3 color;
};

Scatter scattering(uint2 q, uint tag)
{
    Scatter m = (Scatter)0;
    uint id = uint(product(255, image(scene(2240))[q].w)) & 31;
    if ((tag & 7) == 4 || (tag & 3) == 1)
        return m;
    LARP_PRECISE float a = image(scene(2496))[q].w;
    LARP_PRECISE float opacity = 1 - image(scene(3040))[q].y;
    if (id == 19)
    {
        m.active = true;
        m.amount = a;
        uint2 bytes = uint2(product2(255, image(scene(3616))[q].zw));
        uint index = worldWord((bytes.x + (bytes.y << 8)) > 32767 ? 1504 : 1508);
        uint e = scene(1632);
        uint offset = index * 48;
        uint bias = base(e);
        float3 rgb = asfloat(raw(e).Load3(indexed(bias, offset + 16)));
        float3 radius = product3(0.001f, rgb);
        if (any(radius > 0))
        {
            float power = asfloat(raw(e).Load(indexed(bias, offset + 36)));
            float lo = asfloat(raw(e).Load(indexed(bias, offset + 40)));
            float hi = asfloat(raw(e).Load(indexed(bias, offset + 44)));
#ifdef LARP_FAST_REPLACE
            float w = power == 0 ? 1.0f : exp2(power * log2(1 - a));
#else
            float w = exp2(product(power, log2(1 - a)));
#endif
            float x = product(-0.4808983505f, mad(hi - lo, w, lo));
            float3 v = exp2(product3(x, 1 / max(0.0001f, radius)));
            m.color = product3(0.25f * v, mad(v, v, 3));
        }
    }
    else
    {
        // IDs 5 and 27 already have bit 4. ID 27 packs the amount in the high nibble.
        // IDs with bit 3 or bit 18 still adjust the cone when the
        // material supplies no positive amount. The others need bit 4.
        bool optional = id == 2 || id == 3 || id == 4 || id == 11 || id == 12;
        bool masked = id == 7 || id == 18 || id == 20 || id == 28;
        if (optional && !(a > 0))
            return m;
        if (!optional && !masked && id != 5 && id != 27)
            return m;
        m.active = true;
        if (id == 27)
            a = product(float((uint(product(255, a)) >> 4) & 15), 0.0666666701f);
        if (!masked || a > 0)
            m.amount = saturate(product(opacity, a));
        float thickness = product(0.2f, m.amount);
        if (thickness > 0)
        {
            float x = saturate(m.amount + m.amount);
            float e = mad(x * x, 0.0913706869f, -0.09617967159f);
            float v = exp2(product(1 / max(0.0001f, thickness), e));
            m.color = product(product(0.25f, v), mad(v, v, 3));
        }
    }
    m.color = product3(0.9549295306f, m.color);
    return m;
}

LARP_PRECISE float3 scatterLight(Samples s, uint chosen)
{
    float3 sum = 0;
    float total = 0;
    [unroll] for (uint k = 0; k < 4; ++k)
    {
        float w = s.weights[k];
        if (w > 0)
        {
            uint packed = word(pass(128), s.indices[k]);
            float scale = product(exp2(float(int(packed >> 27) - 24)), w);
            float3 rgb = float3((packed >> uint3(0, 9, 18)) & 511);
            sum = k ? mad(scale, rgb, sum) : product3(scale, rgb);
            total = w + total;
        }
    }
    if (total > 0)
        return product3(sum, 1 / total);
    uint packed = word(pass(128), chosen);
    return product3(float3((packed >> uint3(0, 9, 18)) & 511), exp2(float(int(packed >> 27) - 24)));
}

struct Cone
{
    LARP_PRECISE float3 axis;
    LARP_PRECISE float visibility, aperture;
};
Cone cone(float4 bent, float3 n, float invZ, float height, bool special, float strengthScale)
{
    Cone c;
    c.axis = n;
    c.visibility = bent.w;
    c.aperture = -1;
    if (bent.w < 1)
    {
        LARP_PRECISE float k = product(0.05f, asfloat(row(pass(544), 80)).y);
        LARP_PRECISE float t = saturate(product(product(height, k), invZ));
        LARP_PRECISE float2 powers = settings(224).xy;
        LARP_PRECISE float exponent = mad((special ? powers.y : settings(496).w) - powers.x, t, powers.x);
#ifdef LARP_FAST_REPLACE
        c.visibility = exponent == 0 ? 1.0f : exp2(exponent * log2(bent.w));
#else
        c.visibility = exp2(product(exponent, log2(bent.w)));
#endif
        LARP_PRECISE float strength = mad(strengthScale, c.visibility - 1, 1);
        if (strength > 0)
        {
#ifdef LARP_FAST_REPLACE
            if (c.visibility > 0)
            {
                float inv = 1 / c.visibility;
                c.axis = unit(mad(mad(inv, -bent.xyz, n), strength, bent.xyz * inv));
            }
#else
            LARP_PRECISE float inv = 1 / c.visibility;
            c.axis = unit(mad(mad(inv, -bent.xyz, n), strength, product3(bent.xyz, inv)));
#endif
        }
        c.aperture = saturate(1 - strength);
    }
    return c;
}

struct Basis
{
    LARP_PRECISE float dc;
    LARP_PRECISE float3 linearBand, crossBand;
    LARP_PRECISE float diff, zz;
};
Basis harmonics(Cone c)
{
    LARP_PRECISE float3 n = c.axis;
    LARP_PRECISE float a = c.aperture;
    LARP_PRECISE float sq = a * a;
    LARP_PRECISE float m2 = mad(-a, a, 1);
    LARP_PRECISE float m3 = mad(-sq, a, 1);
    LARP_PRECISE float m4 = mad(-sq, sq, 1);
    LARP_PRECISE float scale = mad(3, m4, -(m2 + m2));
    Basis b;
    b.dc = product(0.8862270117f, m2);
    b.linearBand = product3(product3(2.094395161f, n), product(0.488602519f, m3));
    b.crossBand = product3(product3(product3(0.8580855131f, n.xxy), n.zyz), scale);
    b.diff = product(product(0.4290427566f, mad(n.x, n.x, -(n.y * n.y))), scale);
    b.zz = product(mad(n.z * n.z, 0.743123889f, -0.247707963f), scale);
    return b;
}

// The 27 half coefficients are interleaved by channel. The three
// accumulation orders differ, even for the first-order band.
LARP_PRECISE float3 irradiance(uint i, Basis b)
{
    uint e = scene(1056);
    uint off = i * 56;
    uint4 a = raw(e).Load4(indexed(base(e), off));
    uint4 c = raw(e).Load4(indexed(base(e), off + 16));
    uint4 d = raw(e).Load4(indexed(base(e), off + 32));
    uint2 f = raw(e).Load2(indexed(base(e), off + 48));
    LARP_PRECISE float3 v = mad(f16tof32(uint3(a.x, a.x >> 16, a.y)), b.dc, 0);
    v = mad(f16tof32(uint3(a.y >> 16, a.z >> 16, a.w)), b.linearBand.xyy, v);
    v = mad(f16tof32(uint3(a.z, a.w >> 16, c.y)), b.linearBand.yxz, v);
    v = mad(f16tof32(uint3(c.x, c.x >> 16, c.y >> 16)), b.linearBand.zzx, v);
    v = mad(f16tof32(uint3(c.z, c.z >> 16, c.w)), b.crossBand.x, v);
    v = mad(f16tof32(uint3(c.w >> 16, d.x >> 16, d.y)), float3(b.diff, b.crossBand.zz), v);
    v = mad(f16tof32(uint3(d.x, d.y >> 16, d.w)), float3(b.crossBand.z, b.diff, b.crossBand.y), v);
    v = mad(f16tof32(uint3(d.z, d.z >> 16, d.w >> 16)), float3(b.crossBand.yy, b.diff), v);
    v = mad(f16tof32(uint3(f.x, f.x >> 16, f.y)), b.zz, v);
    return max(0, v);
}

LARP_PRECISE float3 diffuse(Samples s, uint chosen, Basis b)
{
    LARP_PRECISE float3 sum = 0;
    LARP_PRECISE float total = 0;
    // Include the fallback in the same loop so only one copy of the
    // coefficient reads and unpacking is needed.
    [loop] for (uint k = 0; k < 5; ++k)
    {
        bool fallback = k == 4;
        if (fallback && total > 0)
            break;
        uint i = fallback ? chosen : s.indices.x;
        LARP_PRECISE float w = s.weights.x;
        s.indices = s.indices.yzwx;
        s.weights = s.weights.yzwx;
        if (!fallback && (!(w > 0) || i == 0xffffffffu))
            continue;
        LARP_PRECISE float3 v = irradiance(i, b);
        if (fallback)
        {
            sum = v;
            break;
        }
        sum = mad(select(v > 1, sqrt(v), v), w, sum);
        total = w + total;
    }
    if (total > 0)
    {
        sum = product3(sum, 1 / total);
        sum = select(sum > 1, sum * sum, sum);
    }
    return product3(exposure(0), product3(0.3183098733f, sum));
}

LARP_PRECISE float3 lighting(float3 color, float z, float3 relative, float nz, float visibility, bool special)
{
    LARP_PRECISE float4 fade = settings(416);
    LARP_PRECISE float2 factors = saturate(mad(z, fade.xz, fade.yw));
    LARP_PRECISE float t = mad(settings(464).z, factors.y - factors.x, factors.x);
    color = mad(params(2016).xyz, product(t, special ? 1 : 0), color);
    LARP_PRECISE float power = param(1860);
    if (power <= 0)
        return color;
    LARP_PRECISE float4 layer = settings(432);
    LARP_PRECISE float4 transform = frame(2224);
    LARP_PRECISE float2 uv = mad(transform.zw, relative.xy, transform.xy);
#ifdef LARP_FAST_REPLACE
    float falloffExp = param(1868);
    float falloff = falloffExp == 0 ? 1.0f : exp2(falloffExp * log2(saturate(mad(relative.z, layer.x, layer.y))));
#else
    LARP_PRECISE float falloff = exp2(product(param(1868), log2(saturate(mad(relative.z, layer.x, layer.y)))));
#endif
    LARP_PRECISE float lod = product(frame(2208).w, saturate(1 - falloff));
    LARP_PRECISE float3 detail = image(scene(2944)).SampleLevel(linearBorder, uv, lod).xyz;
    LARP_PRECISE float blend = 0.1f - nz;
    LARP_PRECISE float scale = mad(saturate(1 - blend), falloff, saturate(blend));
    LARP_PRECISE float3 extra = mad(detail, product(power, product(t, visibility)), frame(2880).yzw);
    extra = product3(product3(world(1276).xyz, extra), scale);
    LARP_PRECISE float4 mask = frame(2256);
    LARP_PRECISE float multiplier = 1;
    if (mask.z != -1)
    {
        LARP_PRECISE float2 d = relative.xy - mask.xy;
        LARP_PRECISE float r = sqrt(mad(d.x, d.x, d.y * d.y));
        LARP_PRECISE float u = saturate(product(mad(mask.z, r, -mask.w), 1 / (1 - mask.w)));
        multiplier = mad(u * u, (-2 * u) + 3, 0.0001f);
    }
    return mad(extra, multiplier, color);
}

LARP_PRECISE float3 tint(float3 relative, float z, bool special)
{
    LARP_PRECISE float3 mapping = world(1756).xyz;
    LARP_PRECISE float2 uv = mad(mapping.yz, relative.xy, asfloat(raw(worldEntry).Load2(worldBias + 1772)));
    LARP_PRECISE float bottom = asfloat(worldWord(1744));
    LARP_PRECISE float height = image(scene(1664)).SampleLevel(linearClamp, uv, 0).x;
    LARP_PRECISE float mask = image(scene(3424)).SampleLevel(linearClamp, uv, 0).x;
    LARP_PRECISE float4 scale = params(1944);
    LARP_PRECISE float3 start = params(1960).xyz;
    LARP_PRECISE float3 end = params(1972).xyz;
    LARP_PRECISE float t = max(0, (special ? 0.0f : 1.0f) - saturate(mad(z, scale.x, scale.y)));
    LARP_PRECISE float3 baseColor = mad(end - start, t, start);
    LARP_PRECISE float delta = mad(-(mapping.x - bottom), height, relative.z - bottom) - param(1988);
    LARP_PRECISE float inv = asfloat(WaveReadLaneFirst(asuint(1 / scale.z)));
    if (isinf(inv))
        inv = abs(inv);
    LARP_PRECISE float a = saturate(product(inv, mad(-scale.z, mask, delta)));
    LARP_PRECISE float b = saturate(product(mask, scale.w));
    return mad(mad(1 - baseColor, a, baseColor - 1), b, 1);
}

LARP_PRECISE float2 atlasUV(float3 view, float3 n, float3 probe)
{
    LARP_PRECISE float3 reflected = mad(-(2 * inner(view, n)), n, view);
    LARP_PRECISE float inv = rsqrt(norm2(probe));
    LARP_PRECISE float3 v = product3(inv, probe);
    LARP_PRECISE float s = v.z >= 0 ? 1 : -1;
    LARP_PRECISE float h = 1 / mad(probe.z, inv, s);
    LARP_PRECISE float2 m = product2(v.xy, h);
    LARP_PRECISE float x = product(s, v.x);
    LARP_PRECISE float xy = product(m.y, v.x);
    LARP_PRECISE float3 rowX = float3(mad(m.x, x, -1), product(s, xy), x);
    LARP_PRECISE float3 rowY = float3(xy, mad(m.y, v.y, -s), v.y);
#ifdef LARP_FAST_REPLACE
    float3 local = float3(dot(rowX, reflected), dot(rowY, reflected), dot(v, reflected));
#else
    LARP_PRECISE float3 local = mad(
        float3(rowX.z, rowY.z, v.z), reflected.z,
        mad(float3(rowX.y, rowY.y, v.y), reflected.y, product3(float3(rowX.x, rowY.x, v.x), reflected.x)));
#endif
    LARP_PRECISE float2 a = abs(local.xy);
    LARP_PRECISE float r = sqrt(1 - abs(local.z));
    LARP_PRECISE float t = product(min(a.x, a.y), 1 / (5.421010862427522e-20f + max(a.x, a.y)));
    // Keep the original angular polynomial and fold, including both offsets.
    LARP_PRECISE float p = mad(t, -0.02513909712f, 0.04190388322f);
    p = mad(p, t, 0.08817707002f);
    p = mad(p, t, -0.2473337352f);
    p = mad(p, t, 0.006157201715f);
    p = mad(p, t, 0.6362265348f);
    LARP_PRECISE float u = a.x < a.y ? mad(-p, t, 0.9999959469f) : mad(p, t, 4.067585451e-6f);
    LARP_PRECISE float edge = mad(r, -u, r);
    LARP_PRECISE float2 folded = local.z < 0 ? float2(mad(-u, r, 1), 1 - edge) : float2(edge, product(u, r));
    folded = asfloat(asuint(folded) ^ (asuint(local.xy) & 0x80000000u));
    return mad(float2(folded.y + folded.x, folded.x - folded.y), 0.5f, 0.5f);
}

LARP_PRECISE float3 atlasLevel(uint i, float2 uv, float level)
{
    LARP_PRECISE float size = float(8u >> (uint(level) & 31));
    LARP_PRECISE float2 q = product2(uv, size);
#ifdef LARP_FAST_REPLACE
    // Level is in [0, 3], so the half-texel interval never inverts.
    q = clamp(q, 0.5f, size - 0.5f);
#else
    LARP_PRECISE float2 lo = min(q, 0.5f);
    LARP_PRECISE float hi = size - 0.5f;
    LARP_PRECISE float2 clamped = max(lo, min(max(q, 0.5f), hi));
    q = select(isnan(q), min(lo, hi), clamped);
#endif
    LARP_PRECISE float2 origin = float2((i << 3) & 2040, (i >> 5) & 134217720);
    LARP_PRECISE float2 coord =
        product2(asfloat(raw(viewEntry).Load2(viewBias + 1812)), mad(product2(8, q), 1 / size, origin));
    return image(scene(2528)).SampleLevel(linearClamp, coord, level).xyz;
}

LARP_PRECISE float3 specular(uint i, float3 view, float3 n, float roughness)
{
    uint e = probeEntry;
    uint bits = raw(e).Load(indexed(probeBias, i * 12 + 8));
    LARP_PRECISE float2 uv = atlasUV(view, n, probeNormal(bits));
    LARP_PRECISE float a = max(0, mad(settings(256).y, roughness, -0.125f));
    LARP_PRECISE float lod = min(2, log2(mad(8, a, 1)));
#ifdef LARP_FAST_REPLACE
    float low = floor(lod);
    float3 c = atlasLevel(i, uv, low);
    float3 d = atlasLevel(i, uv, low + 1);
#else
    LARP_PRECISE float low = min(3, floor(lod));
    LARP_PRECISE float3 c = atlasLevel(i, uv, low);
    LARP_PRECISE float3 d = atlasLevel(i, uv, min(3, low + 1));
#endif
    LARP_PRECISE float f = frac(lod);
    return mad(d - c, f >= 1 ? 0.9999999404f : f, c);
}

LARP_PRECISE float attenuation(float z, float visibility, bool useProfile)
{
    LARP_PRECISE float d = min(10, product(0.02f, z));
#ifdef LARP_FAST_REPLACE
    // Divide both terms of tanh by exp(d). Depth is nonnegative.
    float b = exp2(-2.8853900432f * d);
    float t = saturate((1 - b) / (1 + b));
#else
    LARP_PRECISE float a = exp2(1.4426950216f * d);
    LARP_PRECISE float b = exp2(mad(-1.4426950216f, d, 0));
    LARP_PRECISE float t = saturate((a - b) * (1 / (a + b)));
#endif
    LARP_PRECISE float4 k = settings(224);
    if (useProfile)
        k.zw = settings(240).xy;
#ifdef LARP_FAST_REPLACE
    float attenExp = max(k.z, k.w * (t * t));
    return attenExp == 0 ? 1.0f : exp2(log2(saturate(visibility)) * attenExp);
#else
    return exp2(product(log2(saturate(visibility)), max(k.z, product(k.w, t * t))));
#endif
}

LARP_PRECISE float packColor(float3 color)
{
    color = min(max(color, 0), 65408);
    LARP_PRECISE float m = max(max(max(1.52587890625e-5f, color.x), color.y), color.z);
    uint bias = (asuint(m) + 125845504u) & 0x7f800000u;
    // Use the rounded FP32 sums to obtain the RGB9E5 mantissas.
    LARP_PRECISE float3 biased = asfloat(bias) + color;
    uint3 mantissa = asuint(biased);
    return asfloat(((bias << 4) + 0x10000000u) | (mantissa.z << 18) | (mantissa.y << 9) | (mantissa.x & 511));
}

void halfResolution(Camera cam, uint i, uint2 pixel, float posZ)
{
    uint e = probeEntry;
    uint2 probe = raw(e).Load2(indexed(probeBias, i * 12));
    LARP_PRECISE float z = ray(cam, project(cam, probePixel(probe.x))).z;
    LARP_PRECISE float scale = frame(2752).w;
    uint w = word(pass(0), i);
    LARP_PRECISE float3 fields = saturate(float3(w & 63, (w >> 6) & 31, (w >> 11) & 31) *
                                     float3(0.01587301679f, 0.03225806355f, 0.03225806355f));
    LARP_PRECISE float diff = mad(-z, asfloat(probe.y), posZ);
    fields.x = saturate(product(mad(scale, fields.x, diff), 1 / scale));
    LARP_PRECISE float3 quantized = float3(product(63, fields.x), 31 * fields.y, 31 * fields.z);
    uint3 bits = uint3(quantized);
    writePixel(512, (pixel + 1) >> 1, asfloat(bits.x | (bits.y << 6) | (bits.z << 11)));
}

[numthreads(8, 4, 1)]
void main(uint3 group : SV_GroupID, uint3 lane : SV_GroupThreadID)
{
    tableBase = ud[1].xy;
    gatherEntry = pass(576);
    uint g = group.x + ud[1].z;
    bool checker = asuint(settings(496).z) != 0;
    uint tileIndex = g >> (checker ? 2 : 3);
    // This pass uses the second segment of the tile list.
    uint e = pass(96);
    float2 size = asfloat(raw(e).Load4(base(e) + 68)).xy;
    uint2 tiles = (WaveReadLaneFirst(uint2(size)) + 15) >> 4;
    tileIndex += tiles.x * tiles.y;
    uint tile = WaveReadLaneFirst(word(pass(32), tileIndex));
    uint2 local = lane.xy + uint2((g << 3) & 8, (g & (checker ? 2 : 6)) << 1);
    uint2 p = uint2(tile & 65535, tile >> 16) + local;
    if (checker)
        p.y += local.y + (p.x & 1);
    LARP_PRECISE float4 dims = settings(16);
    if (any(dims.xy - 1 < float2(p)))
        return;
    uint2 mode = asuint(settings(32).zw);
    frameEntry = scene(3936);
    bool clear = image(scene(2752))[p].x == 0;
    if (!clear && all(asuint(frame(2512).zw) != 0))
        clear = flags(scene(1792))[p >> 4].x != 0;
    if (clear)
    {
        if (mode.y != 0)
            writePixel(480, p, 0);
        else
            writePixel(448, p, 0);
        return;
    }

    viewEntry = scene(896);
    worldEntry = scene(992);
    probeEntry = scene(1120);
    exposureEntry = scene(736);
    viewBias = base(viewEntry);
    worldBias = base(worldEntry);
    probeBias = base(probeEntry);
    exposureBias = base(exposureEntry);
    Camera cam = camera();
    LARP_PRECISE float2 pixel = cam.size.xy * saturate((0.5f + float2(p)) * dims.zw);
    uint2 q = uint2(pixel);
    LARP_PRECISE float3 dir = ray(cam, project(cam, q));
    LARP_PRECISE float z = depthAt(cam, q);
    LARP_PRECISE float3 pos = product3(z, dir);
    uint tag = flags(scene(1856))[q].y;
    bool special = (tag & 8) != 0;
    bool useProfile = false;
    LARP_PRECISE float strengthScale = settings(208).w;
    LARP_PRECISE float3 relative = pos - asfloat(row(pass(544), 192)).xyz;
    Scatter scatter = scattering(q, tag);
    useProfile = scatter.active && (tag & 7) == 3;
    if (scatter.active)
        strengthScale =
            mad(settings(240).z - strengthScale, saturate(scatter.amount + scatter.amount), strengthScale);
    LARP_PRECISE float4 surface = image(pass(160))[p];
    LARP_PRECISE float3 n = normal(surface.xyz);
    uint index = (p.x & 127) | ((p.y & 127) << 7) | ((mode.x & 7) << 14);
    LARP_PRECISE float3 noise = (unpackBytes(word(scene(1536), index)) + 0.5f) * 0.00390625f;
    Samples s = gather(cam, asuint(params(1796).xyz), pixel, n, z, pos, noise);
    uint chosen = s.chosen == 0xffffffffu ? s.closest : s.chosen;
    LARP_PRECISE float4 bent = bentNormal(p, n);
    Cone c = cone(bent, n, 1 / z, cam.size.y, special, strengthScale);
    LARP_PRECISE float3 light = diffuse(s, chosen, harmonics(c));
    if (scatter.active)
        light = mad(exposure(0), product3(scatterLight(s, chosen), scatter.color), light);
    light = lighting(light, z, relative, n.z, c.visibility, special);
    LARP_PRECISE float3 rgb = product3(exposure(4), product3(light, tint(relative, z, special)));
    if (mode.y != 0)
        writePixel(480, p, packColor(rgb));
    else
        writePixel(448, p, float4(rgb, 0));

    LARP_PRECISE float visibility = saturate(product(1.176470518f, inner(product3(c.axis, bent.w), n)));
    Buffer<uint2> ages = ResourceDescriptorHeap[slot(scene(1472))]; // R8G8_UINT
    uint age = ages.Load(min(chosen, 134217727u)).y;
#ifdef LARP_FAST_REPLACE
    float decayExp = settings(128).x;
    float decay = decayExp == 0 ? 1.0f : exp2(decayExp * log2(mad(-0.00392156886f, float(age), 1)));
#else
    LARP_PRECISE float decay = exp2(product(settings(128).x, log2(mad(-0.00392156886f, float(age), 1))));
#endif
    LARP_PRECISE float2 quantized = float2(product(7, visibility), 15 * decay);
    uint packed = (s.total == 0 ? 128 : 0) | (uint(quantized.x) << 4) | uint(quantized.y);
    writePixel(352, p, float4(asfloat(packed), 0, 0, 0));

    uint mask = flags(pass(256))[p].y;
    LARP_PRECISE float3 view = unit(dir);
    if (mask & 4)
    {
        LARP_PRECISE float4 other = image(pass(320))[p];
        LARP_PRECISE float roughness = max(0.001f, other.w * other.w);
        LARP_PRECISE float3 v = specular(chosen, view, normal(other.xyz), roughness);
        writePixel(384, p, float4(product3(v, attenuation(z, visibility, useProfile)), 0));
    }
    else
        writePixel(384, p, 0);
    if (mask & 8)
    {
        LARP_PRECISE float r = float(uint(product(255, surface.w)) & 127) * 0.007874015719f;
        writePixel(416, p, float4(specular(chosen, view, n, max(0.001f, r * r)), 0));
    }
    if (((p.x | p.y) & 1) == 0)
        halfResolution(cam, chosen, p, pos.z);
}
