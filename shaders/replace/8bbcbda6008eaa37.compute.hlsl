#include "fast_math.hlsli"

// Classified volumetric gather. Each lane integrates one ray and the deepest
// member of each 3 x 3 neighbourhood also fills its column of 68 slices.
#include "view_heap_layout.hlsli"

cbuffer UserData : register(b0) { uint4 ud[2]; }
ByteAddressBuffer tables : register(t252, space1);
ByteAddressBuffer shifts : register(t253, space1);
SamplerState s0 : register(s0);
SamplerState s1 : register(s1);
SamplerState s2 : register(s2);
SamplerState s3 : register(s3);
SamplerState s4 : register(s4);
SamplerState s5 : register(s5);
SamplerState s6 : register(s6);
SamplerComparisonState s7 : register(s7);

// User dwords 4 and 5 are byte addresses. A tagged raw view embeds its
// byte offset. Untagged structured data uses the fixed-size shift table.
// Constant rows are already aligned and need no per-slot correction.
uint entry(uint table, uint offset) { return tables.Load(((table + offset) >> 5) << 2); }
uint scene(uint offset) { return entry(ud[1].x, offset); }
uint pass(uint offset) { return entry(ud[1].y, offset); }
uint slot(uint e) { return min(e & 0xcfffffffu, NULL_SLOT); }
ByteAddressBuffer raw(uint e)
{
    ByteAddressBuffer b = ResourceDescriptorHeap[min(int(e) < 0 ? HEAP_VIEW_SLOT : (e & 0xfffffffu), NULL_SLOT)];
    return b;
}
uint bias(uint e)
{
    return int(e) < 0 ? ((e << 4) | ((e >> 26) & 12)) : shifts.Load(min(e & 0xcfffffffu, 2097151u) << 2);
}
uint rowBase(uint e) { return int(e) < 0 ? e << 4 : 0; }

// Use eager boolean operations on independent tests to avoid short-circuit
// branches inside the march. The legacy multiply returns positive zero even for zero times infinity.
#ifdef LARP_FAST_REPLACE
float product(float a, float b) { return LARP_LEGACY_MUL(a, b); }
#else
precise float product(float a, float b) { return ((a == 0) | (b == 0)) ? 0 : a * b; }
#endif
// A NaN in either variable argument selects the lower candidate.
LARP_PRECISE float median(float a, float b, float c)
{
#ifdef LARP_FAST_REPLACE
    return fastMedian(a, b, c);
#else
    LARP_PRECISE float lo = min(a, b);
    return isnan(a) | isnan(c) ? min(lo, c) : max(lo, min(max(a, b), c));
#endif
}

int sliceFor(float distanceAlongRay, float invRange, float2 config)
{
    LARP_PRECISE float scaled = saturate(product(distanceAlongRay, invRange));
    LARP_PRECISE float slice = product(product(68, config.x), log2(mad(scaled, config.y, 1)));
    return int(slice);
}

// Return false on the translator's loop limit. A limit hit aborts the
// lane before any remaining pixel outputs, even on the last span.
bool storeSlices(RWTexture3D<float4> radiance, RWTexture3D<float4> transmission, uint2 cell,
                 int begin, int end, int last, float3 scatter, float3 transmit)
{
    if (begin >= end) return true;
    uint count = uint(end) - uint(begin);
    [loop] for (uint i = 0; i < min(count, 4096u); ++i)
    {
        uint slice = uint(begin) + i;
        radiance[uint3(cell, slice)] = float4(scatter, 0);
        transmission[uint3(cell, slice)] = float4(transmit, int(slice) > last ? 0 : 1);
    }
    return count <= 4096;
}

float scaleForCutoff(float v) { return isinf(v) ? abs(v) : v; }

// The four temporal phases share a constant table with the two sets of
// noise offsets. Retain the translator's tail values for out-of-range indices.
uint pattern(uint i)
{
    if (i < 4)
        return (0xd8u >> (2 * i)) & 3;
    if (i < 31)
        return ((0xfab8880u >> i) & 1) != 0 ? 0x3f000000u : 0;
    return i == 31 ? 0xbf810000u : 0xbf9f0000u;
}

float3 patternOffset(uint start)
{
    uint3 index = min((start + uint3(0, 1, 2)) & 0x3fffffffu, 69u);
    return asfloat(uint3(pattern(index.x), pattern(index.y), pattern(index.z)));
}

LARP_PRECISE float3 product3(float3 a, float3 b)
{
    return float3(product(a.x, b.x), product(a.y, b.y), product(a.z, b.z));
}

LARP_PRECISE float2 intersectSphere(float3 ray, float length2, float3 p, float radius)
{
    LARP_PRECISE float b = mad(p.z, ray.z, mad(p.x, ray.x, product(p.y, ray.y))) * 2;
    LARP_PRECISE float c = (p.z * p.z + (p.y * p.y + p.x * p.x)) - radius * radius;
    LARP_PRECISE float disc = mad(b, b, -product(c, product(4, length2)));
    if ((length2 == 0) | (disc < 0)) return -1;
    LARP_PRECISE float root = sqrt(disc);
    LARP_PRECISE float inv = 1 / (length2 + length2);
    return float2(product(-b - root, inv), product(root - b, inv));
}

// Each of the four density channels has a 112-byte profile. The light
// march evaluates only two noise octaves and uses an extra scale.
#ifdef LARP_FAST_REPLACE
// Both the view and lighting marches use the same frame response at every step.
static float4 frameResponse;
#endif

LARP_PRECISE float density(ByteAddressBuffer frame, uint base, uint channel, float height, float amount,
                      float3 a, float3 b, float previous, bool lighting)
{
    uint start = base + 2976 + channel * 112;
    LARP_PRECISE float4 low = asfloat(frame.Load4(start));
    LARP_PRECISE float4 high = asfloat(frame.Load4(start + 16));
    LARP_PRECISE float4 ramp = asfloat(frame.Load4(start + 32));
    LARP_PRECISE float4 first = asfloat(frame.Load4(start + 48));
    LARP_PRECISE float4 second = asfloat(frame.Load4(start + 64));
#ifdef LARP_FAST_REPLACE
    float4 response = frameResponse;
#else
    LARP_PRECISE float4 response = asfloat(frame.Load4(base + 2384));
#endif
    LARP_PRECISE float t = saturate(mad(height, ramp.w, ramp.z));
    LARP_PRECISE float4 weight = mad(high - low, t, low);
    LARP_PRECISE float3 noise = mad(second.xyz, b, product3(first.xyz, a));
    LARP_PRECISE float bias = mad(second.w - first.w, amount, first.w);
    LARP_PRECISE float strength = product(weight.w, saturate(product(ramp.x, amount)));
    LARP_PRECISE float value;
    LARP_PRECISE float delta;
    if (lighting)
    {
        LARP_PRECISE float scale = asfloat(frame.Load(start + 96));
        value = max(0, product(strength, mad(noise.x, weight.x, mad(noise.y, weight.y, bias))));
        delta = mad(-value, scale, amount);
        value = product(scale, value);
    }
    else
    {
#ifdef LARP_FAST_REPLACE
        float detail = dot(noise, weight.xyz);
#else
        LARP_PRECISE float detail = mad(noise.z, weight.z, mad(noise.x, weight.x, product(noise.y, weight.y)));
#endif
        value = max(0, product(strength, bias + detail));
        delta = amount - value;
    }
    LARP_PRECISE float edge = saturate(mad(abs(delta), response.y, response.x));
    // The disabled channel must preserve the previous maximum, even for NaNs.
    return !(amount > 0) ? previous : max(previous, product(mad(response.w - response.z, edge, response.z), value));
}

struct Cascades
{
    float3 scale[4], offset[4];
    float limit;
    bool useDepth, useFirst;
};

struct Projection
{
    uint level;
    float3 coord;
    float row;
    float extent;
};

LARP_PRECISE float extent(float3 p, bool useDepth)
{
    LARP_PRECISE float r = max(abs(p.x), abs(p.y));
    if (useDepth)
        r = max(product(5.0000005f, max(0, abs(p.z - 0.5f) - 0.4f)), r);
    return r;
}

// Pick the first cascade inside the margin, falling back to the fourth.
// The unscaled row is needed when interpolating taps in one cascade.
Projection project(Cascades c, float3 pointInLight)
{
    Projection p;
    [unroll] for (int i = 3; i >= 0; --i)
    {
        LARP_PRECISE float3 q = mad(c.scale[i], pointInLight, c.offset[i]);
        LARP_PRECISE float r = extent(q, c.useDepth);
        if ((i == 3) | (((i != 0) | c.useFirst) & (c.limit > r)))
        {
            p.level = i;
            p.extent = r;
            p.coord = q;
        }
    }
    LARP_PRECISE float row = (0.5f + float(p.level)) + p.coord.y;
    p.row = row;
    p.coord.xy = float2(0.5f + p.coord.x, product(0.25f, row));
    return p;
}

bool inside(Projection p)
{
    return !((p.coord.z < 0) | (p.coord.z > 1)) & (abs(p.extent) <= 0.5f);
}

LARP_PRECISE float3 lightSpace(float3 q, float3 x, float3 y, float3 z)
{
    return mad(z, q.z, mad(y, q.y, product3(x, q.x)));
}

LARP_PRECISE float3 shadowTint(Projection p, Texture2D<float4> depth, Texture2D<float4> tint)
{
    if (depth.SampleLevel(s6, p.coord.xy, 0).x < p.coord.z)
        return tint.SampleLevel(s0, p.coord.xy, 0).xyz;
    return 1;
}

LARP_PRECISE float compareShadow(float3 p, Texture2D<float4> map)
{
    return map.SampleCmpLevelZero(s7, p.xy, p.z);
}

[numthreads(8, 4, 1)]
void main(uint3 group : SV_GroupID, uint3 lane : SV_GroupThreadID)
{
    ByteAddressBuffer frame = raw(scene(3232));
    uint frameBase = rowBase(scene(3232));
#ifdef LARP_FAST_REPLACE
    frameResponse = asfloat(frame.Load4(frameBase + 2384));
#endif
    ByteAddressBuffer camera = raw(pass(64));
    uint cameraBase = bias(pass(64));
    ByteAddressBuffer view = raw(scene(288));
    uint viewBase = bias(scene(288));
    ByteAddressBuffer volume = raw(scene(256));
    uint volumeBase = bias(scene(256));
    ByteAddressBuffer origin = raw(pass(640));
    uint originBase = rowBase(pass(640));
    ByteAddressBuffer sky = raw(scene(3168));
    uint skyBase = rowBase(scene(3168));
    ByteAddressBuffer screen = raw(scene(3200));
    uint screenBase = rowBase(scene(3200));
    ByteAddressBuffer shadow = raw(pass(608));
    uint shadowBase = rowBase(pass(608));
    ByteAddressBuffer sun = raw(pass(0));
    uint sunBase = bias(pass(0));
    ByteAddressBuffer exposure = raw(scene(192));
    uint exposureBase = bias(scene(192));
    ByteAddressBuffer light = raw(scene(352));
    uint lightBase = bias(scene(352));
    Texture2D<float4> depthMap = ResourceDescriptorHeap[slot(pass(128))];
    Texture2D<float4> surfaceMap = ResourceDescriptorHeap[slot(pass(160))];
    Texture2D<float4> densityDepth = ResourceDescriptorHeap[slot(pass(192))];
    Texture2D<float4> materialMap = ResourceDescriptorHeap[slot(pass(256))];
#ifndef LARP_FAST_REPLACE
    RWTexture2D<float4> materialThroughput = ResourceDescriptorHeap[slot(pass(288))];
    RWTexture2D<float4> fullThroughput = ResourceDescriptorHeap[slot(pass(320))];
#endif
    RWTexture3D<float4> volumeThroughput = ResourceDescriptorHeap[slot(pass(352))];
    RWTexture3D<float4> volumeScatter = ResourceDescriptorHeap[slot(pass(384))];
#ifndef LARP_FAST_REPLACE
    RWTexture2D<float4> luminanceOut = ResourceDescriptorHeap[slot(pass(416))];
    RWTexture2D<float4> materialColor = ResourceDescriptorHeap[slot(pass(448))];
    RWTexture2D<float4> motionOut = ResourceDescriptorHeap[slot(pass(480))];
    RWTexture2D<float4> fullColor = ResourceDescriptorHeap[slot(pass(512))];
    RWTexture2D<float4> clearOut = ResourceDescriptorHeap[slot(pass(544))];
    RWTexture2D<float4> densityOut = ResourceDescriptorHeap[slot(pass(576))];
#endif
    Texture2D<float4> phaseMap = ResourceDescriptorHeap[slot(scene(1088))];
    Texture3D<float4> stepMap = ResourceDescriptorHeap[slot(scene(1120))];
    Texture2DArray<float4> skyLower = ResourceDescriptorHeap[slot(scene(1152))];
    Texture3D<float4> mieMap = ResourceDescriptorHeap[slot(scene(1280))];
    Texture2D<float4> shadowColors = ResourceDescriptorHeap[slot(scene(1344))];
    Texture3D<float4> groundNoise = ResourceDescriptorHeap[slot(scene(1376))];
    Texture2D<float4> shadowDepth = ResourceDescriptorHeap[slot(scene(1600))];
    Texture3D<float4> stepBounds = ResourceDescriptorHeap[slot(scene(1696))];
    Texture2D<float4> opticalMap = ResourceDescriptorHeap[slot(scene(2048))];
    Texture2D<float4> localMap = ResourceDescriptorHeap[slot(scene(2112))];
    Texture2D<float4> shadowBounds = ResourceDescriptorHeap[slot(scene(2144))];
    Texture2D<uint4> depthBits = ResourceDescriptorHeap[slot(scene(2272))];
    Texture2DArray<float4> jitterMap = ResourceDescriptorHeap[slot(scene(2400))];
    Texture3D<float4> ambientMap = ResourceDescriptorHeap[slot(scene(2528))];
    Texture3D<float4> airMap = ResourceDescriptorHeap[slot(scene(2560))];
    Texture3D<float4> scatterMap = ResourceDescriptorHeap[slot(scene(2656))];
    Texture3D<float4> rayleighMap = ResourceDescriptorHeap[slot(scene(2784))];
    Texture1D<float4> altitudeMap = ResourceDescriptorHeap[slot(scene(2848))];
    Texture3D<float4> extinctionMap = ResourceDescriptorHeap[slot(scene(2944))];
    Texture3D<float4> cloudLighting = ResourceDescriptorHeap[slot(scene(3104))];
    Texture2D<float4> skyMap = ResourceDescriptorHeap[slot(scene(608))];
    Texture2D<float4> shadowMap = ResourceDescriptorHeap[slot(scene(640))];
    Texture3D<float4> noiseMap = ResourceDescriptorHeap[slot(scene(768))];
    Texture2D<float4> terrainMap = ResourceDescriptorHeap[slot(scene(800))];
    Texture3D<float4> cloudMap = ResourceDescriptorHeap[slot(scene(832))];
    Texture2DArray<float4> skyUpper = ResourceDescriptorHeap[slot(scene(992))];

    // The classified list starts after two full grids. Only the low two
    // bytes of a packed tile participate in the 8 x 4 pixel address.
    uint2 grid = frame.Load2(frameBase + 2416);
    // User dword 7 is Other(260), the base group of a split dispatch.
    uint index = group.x + ud[1].w + 2 * grid.x * grid.y;
    Buffer<uint> tiles = ResourceDescriptorHeap[slot(pass(32))];
    uint tile = tiles.Load(min(index, 134217727u));
    uint2 pixel = lane.xy + (uint2(tile, tile >> 8) & 255) * uint2(8, 4);
    uint2 cell = pixel / 3;

    uint4 pixelScale = frame.Load4(frameBase + 432u);
    uint4 octaveScale = frame.Load4(frameBase + 2400u);
    uint4 rayRowZ = camera.Load4(cameraBase + 40u);
    uint2 dimensions = camera.Load2(cameraBase + 68u);
    uint2 maskSize = view.Load2(viewBase + 900u);
    uint4 rayRowX = camera.Load4(cameraBase + 16u);
    uint4 rayRowY = camera.Load4(cameraBase + 28u);
    LARP_PRECISE float4 surface = surfaceMap[pixel];
    uint quadrant = uint(surface.x);
    uint2 fullPixel = 2 * pixel + uint2((quadrant == 1) | (quadrant == 2), (quadrant == 2) | (quadrant == 3));
    LARP_PRECISE float2 uv = asfloat(pixelScale.xy) * (float2(fullPixel) + 0.5f);
    LARP_PRECISE float uvX = uv.x, uvY = uv.y;
    uint2 samplePixel = uint2(asfloat(dimensions) * uv);
    uint4 depthMask = depthBits[min(maskSize - 1, uint2(samplePixel.x, samplePixel.y >> 4))];
    LARP_PRECISE float ndcX = mad(uvX, 2, -1);
    LARP_PRECISE float ndcY = mad(uvY, -2, 1);

    // Every tie passes the original depth test. Do not elect one lane.
    LARP_PRECISE float maxDepth = 0;
    [unroll] for (uint y = 0; y < 3; ++y)
        [unroll] for (uint x = 0; x < 3; ++x)
            maxDepth = max(maxDepth, surfaceMap[3 * cell + uint2(x, y)].y);
    bool writeVolume = surface.y == maxDepth;
    LARP_PRECISE float rayX = mad(asfloat(rayRowX.x), ndcX, mad(ndcY, asfloat(rayRowX.y), asfloat(rayRowX.z)));
    LARP_PRECISE float rayY = mad(asfloat(rayRowY.x), ndcX, mad(ndcY, asfloat(rayRowY.y), asfloat(rayRowY.z)));
    LARP_PRECISE float rayZ = mad(asfloat(rayRowZ.x), ndcX, mad(ndcY, asfloat(rayRowZ.y), asfloat(rayRowZ.z)));
    LARP_PRECISE float nearDepth = 0;
    if ((depthMask.x & (1u << (samplePixel.y & 15))) != 0)
    {
        LARP_PRECISE float4 depths = depthMap.GatherRed(s0, float2(uvX, uvY));
        LARP_PRECISE float nearest = min(min(min(depths.x, depths.y), depths.z), depths.w);
        if (nearest > 0)
        {
            uint2 depthParams = camera.Load2(cameraBase + 8u);
            LARP_PRECISE float linearDepth = product(asfloat(depthParams.x),
                (1.0f / ((asfloat(depthParams.y) + 1.0f) - nearest)));
            nearDepth = max(0.0f, linearDepth);
        }
    }

    uint4 eyePosition = origin.Load4(originBase + 192);
    uint4 sliceParams = volume.Load4(volumeBase + 592);
    uint4 layerBounds = frame.Load4(frameBase + 992);
    uint4 shell = frame.Load4(frameBase + 2320);
    uint4 planet = sky.Load4(skyBase + 32);
    LARP_PRECISE float3 negativeOrigin = 0.0f - asfloat(eyePosition.xyz);
    LARP_PRECISE float eyeX = negativeOrigin.x, eyeY = negativeOrigin.y, eyeZ = negativeOrigin.z;
    LARP_PRECISE float3 directionWS = float3(rayX, rayY, rayZ);
    LARP_PRECISE float rayLength2 = mad(rayZ, rayZ, mad(rayX, rayX, rayY * rayY));
    LARP_PRECISE float3 sphere = float3(-asfloat(eyePosition.xy) - asfloat(sliceParams.zw),
        asfloat(shell.z) + -asfloat(eyePosition.z));
    LARP_PRECISE float2 boundsWS = intersectSphere(directionWS, rayLength2, sphere, asfloat(layerBounds.y) + asfloat(shell.z));
    LARP_PRECISE float3 skyCenter = product3(0.001f, negativeOrigin) - asfloat(planet.yzw);
    skyCenter.z = asfloat(planet.x) + skyCenter.z;
    LARP_PRECISE float2 boundsSky = 1000 * intersectSphere(directionWS, rayLength2, skyCenter, asfloat(planet.x));
    LARP_PRECISE float depthLimit = 0;
    if (all(boundsSky > 0) & (asfloat(camera.Load(cameraBase + 56)) < surface.y))
        depthLimit = min(min(surface.y, boundsSky.x), boundsSky.y);
    else if (any(boundsWS > 0))
        depthLimit = min(surface.y, max(boundsWS.x, boundsWS.y));
    uint4 viewport = screen.Load4(screenBase + 0u);
    uint4 marchParams = frame.Load4(frameBase + 2048u);
    LARP_PRECISE float farDepth = min(asfloat(marchParams.z), depthLimit);
    LARP_PRECISE float4 blueNoise = jitterMap[uint3(fullPixel & 63, 0)];
    uint patternIndex = uint(int(asfloat(frame.Load(frameBase + 1200)))) & 0x3fffffffu;
    LARP_PRECISE float4 densityLimit = densityDepth[uint2(uint(product(asfloat(viewport.z),
        uvX)), uint(product(asfloat(viewport.w), uvY)))];
    uint materialEnabled = ((octaveScale.w >> 9u) & 1u);
    LARP_PRECISE float phaseOffset = product(0.25f, float(int(pattern(min(patternIndex, 69u)))));
    LARP_PRECISE float jitterFrac = frac((phaseOffset + blueNoise.x));
    LARP_PRECISE float jitter = ((jitterFrac >= 1.0f) ? 0.99999994f : jitterFrac);
    LARP_PRECISE float materialDepth;
    bool hasMaterial = false;
    if (materialEnabled != 0)
    {
        LARP_PRECISE float4 material = materialMap[pixel];
        materialDepth = material.x;
        hasMaterial = asuint(material.x) != 0xffffffffu;
    }
    else
    {
        materialDepth = asfloat(0xffffffffu);
    }
    uint4 limits = frame.Load4(frameBase + 1040u);
    LARP_PRECISE float cutoff = asfloat(limits.z);
    LARP_PRECISE float3 scatter = 0, transmission = 1;
    LARP_PRECISE float3 materialScatter = 0, materialTransmission = 1;
    LARP_PRECISE float3 weightedMotion = 0;
    LARP_PRECISE float totalWeight = 0, weightedDepth = 0, filteredDepth = nearDepth;
    LARP_PRECISE float previousSliceDepth = 0, distanceAlongRay = nearDepth;
    LARP_PRECISE float maxDensity = 0, steps = 0, boundary = 0;
    bool crossedMaterial = false;
    if ((cutoff < 1) & (nearDepth <= farDepth))
    {
        // Phase functions depend only on the ray. Preserve the order of the
        // polynomial and the explicit fused multiply-adds.
        LARP_PRECISE float invLength = rsqrt(rayLength2);
        LARP_PRECISE float unitY = product(invLength, rayY);
        LARP_PRECISE float unitX = product(invLength, rayX);
        LARP_PRECISE float unitZ = product(invLength, rayZ);
#ifndef LARP_FAST_REPLACE
        uint4 phaseGain = frame.Load4(frameBase + 1136u);
#endif
        uint4 sunAxis = frame.Load4(frameBase + 1168u);
        uint4 turbulence = frame.Load4(frameBase + 2016u);
#ifndef LARP_FAST_REPLACE
        uint4 stepParams = frame.Load4(frameBase + 2448u);
#endif
        uint4 shadowParams = frame.Load4(frameBase + 2560u);
        uint4 cloudParams = frame.Load4(frameBase + 2848u);
        LARP_PRECISE float anisotropy2 = (asfloat(shadowParams.x) * asfloat(shadowParams.x));
        LARP_PRECISE float cosXY = mad(asfloat(sunAxis.x), unitX, product(asfloat(sunAxis.y), unitY));
        LARP_PRECISE float mie2 = (asfloat(sky.Load4(skyBase + 96u).w) * asfloat(sky.Load4(skyBase + 96u).w));
        LARP_PRECISE float sunCos = min(max(mad(asfloat(sunAxis.z), unitZ, cosXY), -1.0f), 1.0f);
        LARP_PRECISE float logForward = product(-0.1429086f, (1.0f / (-1.67154f + asfloat(turbulence.w))));
        LARP_PRECISE float absCos = abs(sunCos);
        bool facingSun = (0.0f < sunCos);
#ifdef LARP_FAST_REPLACE
        float tintGain = asfloat(frame.Load(frameBase + (facingSun ? 1136u : 1140u)));
#endif
        LARP_PRECISE float forwardG = exp2(logForward);
        LARP_PRECISE float widthTerm = product(11.964097f, (1.0f / (5.52825f + asfloat(turbulence.w))));
        LARP_PRECISE float mieGain = product(product(0.119366206f, (1.0f - mie2)), (1.0f / (2.0f + mie2)));
        LARP_PRECISE float cosFactor = mad(sunCos, sunCos, 1.0f);
        LARP_PRECISE float angleRoot = sqrt((1.0f - absCos));
        LARP_PRECISE float acosPoly = mad(absCos, mad(absCos, mad(absCos, -0.0187293f, 0.074261f), -0.2121144f), 1.5707288f);
        LARP_PRECISE float forwardG2 = (forwardG * forwardG);
        LARP_PRECISE float acute = (angleRoot * acosPoly);
        LARP_PRECISE float obtuse = mad(-angleRoot, acosPoly, 3.1415927f);
        LARP_PRECISE float phaseWidth = exp2((5.229611f - widthTerm));
        LARP_PRECISE float phaseMix = product(0.8642969f, (1.0f / (-0.641583f + asfloat(turbulence.w))));
        LARP_PRECISE float phaseV = saturate(product(2.864789f, acute));
        LARP_PRECISE float4 phaseSample = phaseMap.SampleLevel(s0, float2((facingSun ? 0.4375f : 0.5625f), phaseV), 0.0f);
        LARP_PRECISE float logBackward = product(3.1837249f, (1.0f / (3.91029f + asfloat(turbulence.w))));
        LARP_PRECISE float rayleigh = product(0.059683103f, cosFactor);
        LARP_PRECISE float backwardG = exp2((-0.61882097f - logBackward));
        LARP_PRECISE float minusTwiceCos = -((sunCos + sunCos));
        LARP_PRECISE float mieBase = mad(asfloat(sky.Load4(skyBase + 96u).w), minusTwiceCos, (1.0f + mie2));
        LARP_PRECISE float backwardG2 = (backwardG * backwardG);
#ifndef LARP_FAST_REPLACE
        LARP_PRECISE float shadowLog = product(1.5f, log2(mad(asfloat(shadowParams.x), minusTwiceCos, (1.0f + anisotropy2))));
#endif
        LARP_PRECISE float normalization = (1.0f + product((1.0f + (backwardG2 + backwardG2)), (0.33333334f * phaseWidth)));
#ifdef LARP_FAST_REPLACE
        float backwardWeight = inversePhasePower(mad(minusTwiceCos, backwardG, 1 + backwardG2));
        float forwardWeight = inversePhasePower(mad(minusTwiceCos, forwardG, 1 + forwardG2));
#else
        LARP_PRECISE float backwardWeight = (1.0f / exp2(product(1.5f, log2(mad(minusTwiceCos,
            backwardG, (1.0f + backwardG2))))));
        LARP_PRECISE float forwardWeight = (1.0f / exp2(product(1.5f, log2(mad(minusTwiceCos,
            forwardG, (1.0f + forwardG2))))));
#endif
        LARP_PRECISE float forwardPhase = product(product(0.07957747f, (1.0f - forwardG2)), forwardWeight);
        LARP_PRECISE float backwardPhase = product(product(product(0.07957747f,
            (1.0f - backwardG2)), backwardWeight), mad((sunCos * sunCos), phaseWidth, 1.0f));
#ifdef LARP_FAST_REPLACE
        float shadowPhase = 0.07957747f * (1 - anisotropy2) *
            inversePhasePower(mad(asfloat(shadowParams.x), minusTwiceCos, 1 + anisotropy2));
#else
        LARP_PRECISE float shadowPhase = product(0.07957747f, product((1.0f - anisotropy2), (1.0f / exp2(shadowLog))));
#endif
        LARP_PRECISE float lookupV = product(1.9098593f, (-0.5235988f + ((-0.0f < sunCos) ? obtuse : acute)));
#ifdef LARP_FAST_REPLACE
        float mie = mieGain * cosFactor * inversePhasePower(mieBase);
#else
        LARP_PRECISE float mie = product(product(mieGain, cosFactor), (1.0f / exp2(product(1.5f, log2(mieBase)))));
#endif
        LARP_PRECISE float cloudPhase = mad(exp2((-0.96067333f - phaseMix)), mad(backwardPhase,
            (1.0f / normalization), -forwardPhase), forwardPhase);

        uint stepBudget = shell.y;
#ifdef LARP_FAST_REPLACE
        // sampleDepth is nonnegative. Adding the eye back to the sample
        // leaves depth * ray, so both distance fades can share its length.
        float rayLength = rayLength2 * invLength;
        bool skipShadow = shadow.Load(shadowBase + 60u) == 0u;
        float shadowRayWeight = 0;
        // A disabled shadow pass need not provide sun data.
        if (!skipShadow && asfloat(shadowParams.z) > nearDepth)
        {
            float3 shadowDirection = -asfloat(sun.Load3(sunBase + 272));
            float cosine = dot(float3(unitX, unitY, unitZ), shadowDirection);
            float angle = mad(mad(cosine * cosine, -0.698131f, -0.872664f), cosine, 1.5707964f);
            shadowRayWeight = saturate(1 - 0.31830987f * angle);
        }
        float countRange = asfloat(cloudParams.y) - 2;
#endif
        LARP_PRECISE float stepLimit = 0.1f;
        [loop] for (uint iteration = 0; ; ++iteration)
        {
            LARP_PRECISE float stepLength = min(stepLimit, max(0.01f, (farDepth - distanceAlongRay)));
            LARP_PRECISE float sampleDistance = mad(stepLength, jitter, distanceAlongRay);
            LARP_PRECISE float sampleDepth = min(sampleDistance, farDepth);
            LARP_PRECISE float sampleY = mad(sampleDepth, rayY, eyeY);
            LARP_PRECISE float sampleX = mad(sampleDepth, rayX, eyeX);
            LARP_PRECISE float sampleZ = mad(sampleDepth, rayZ, eyeZ);
#ifdef LARP_FAST_REPLACE
            float worldDistance = sampleDepth * rayLength;
#endif
            LARP_PRECISE float radialY = (sampleY - asfloat(sliceParams.w));
            LARP_PRECISE float radialX = (sampleX - asfloat(sliceParams.z));
            LARP_PRECISE float radialZ = (asfloat(shell.z) + sampleZ);
            LARP_PRECISE float kmY = product(0.001f, sampleY);
            LARP_PRECISE float kmX = product(0.001f, sampleX);
            LARP_PRECISE float kmZ = mad(0.001f, sampleZ, asfloat(planet.x));
            LARP_PRECISE float shellDistance = sqrt(mad(radialZ, radialZ, mad(radialX, radialX, (radialY * radialY))));
            LARP_PRECISE float planetDistance = sqrt(mad(kmZ, kmZ, mad(kmX, kmX, (kmY * kmY))));
            LARP_PRECISE float relativeHeight = product(((shellDistance - asfloat(shell.z)) - asfloat(layerBounds.x)),
                asfloat(layerBounds.z));
            LARP_PRECISE float height = saturate(relativeHeight);
            LARP_PRECISE float skyZ;
            LARP_PRECISE float skyX;
            LARP_PRECISE float skyY;
            if ((0.05f + asfloat(planet.x)) >= planetDistance)
            {
                LARP_PRECISE float altitude = (planetDistance - asfloat(planet.x));
                LARP_PRECISE float invRadius = (1.0f / planetDistance);
                LARP_PRECISE float upperHeight = (asfloat(sky.Load4(skyBase + 80u).x) - asfloat(planet.x));
                LARP_PRECISE float clampedHeight = median(altitude, 0.05f, upperHeight);
                LARP_PRECISE float clampedRadius = (asfloat(planet.x) + clampedHeight);
                skyZ = product(clampedRadius, product(kmZ, invRadius));
                skyX = product(clampedRadius, product(kmX, invRadius));
                skyY = product(clampedRadius, product(kmY, invRadius));
            }
            else
            {
                skyZ = kmZ;
                skyX = kmX;
                skyY = kmY;
            }
            LARP_PRECISE float lookupDepth = sqrt(product(asfloat(marchParams.w), sampleDepth));
            LARP_PRECISE float sunXY = mad(asfloat(sunAxis.x), skyX, product(asfloat(sunAxis.y), skyY));
            LARP_PRECISE float4 rayleighSample = rayleighMap.SampleLevel(s1, float3(uvX, uvY, lookupDepth), 0.0f);
            LARP_PRECISE float4 mieSample = mieMap.SampleLevel(s1, float3(uvX, uvY, lookupDepth), 0.0f);
            LARP_PRECISE float sunDot = mad(asfloat(sunAxis.z), skyZ, sunXY);
            LARP_PRECISE float4 airDensity = airMap.SampleLevel(s1, float3(uvX, uvY, lookupDepth), 0.0f);
            LARP_PRECISE float4 airExtinction = extinctionMap.SampleLevel(s1, float3(uvX, uvY, lookupDepth), 0.0f);
            LARP_PRECISE float4 multipleScatter = scatterMap.SampleLevel(s1, float3(uvX, uvY, lookupDepth), 0.0f);
            LARP_PRECISE float projection = -sunDot;
            LARP_PRECISE float tangentY = mad(projection, asfloat(sunAxis.y), skyY);
            LARP_PRECISE float tangentX = mad(projection, asfloat(sunAxis.x), skyX);
            LARP_PRECISE float tangentZ = mad(projection, asfloat(sunAxis.z), skyZ);
            uint4 curve = sky.Load4(skyBase + 176u);
            uint4 airRange = sky.Load4(skyBase + 192u);
            uint4 airScale = sky.Load4(skyBase + 224u);
            LARP_PRECISE float tangentLength = sqrt(mad(tangentZ, tangentZ, mad(tangentX, tangentX, (tangentY * tangentY))));
            LARP_PRECISE float horizon = max(((0.0f < sunDot) ? 1.0f : 0.0f),
                saturate(((1.0f - asfloat(planet.x)) + tangentLength)));
            LARP_PRECISE float normalizedDepth = saturate(product(asfloat(airScale.x), sampleDepth));
            LARP_PRECISE float curveOffset = product(asfloat(curve.w), (asfloat(curve.z) - normalizedDepth));
            LARP_PRECISE float curveValue;
            if (asfloat(curve.z) > normalizedDepth)
                curveValue = product(product(asfloat(curve.z), normalizedDepth), 1 / (curveOffset + normalizedDepth));
            else
                curveValue = mad(product(1 - asfloat(curve.z), normalizedDepth - 1),
                    1 / ((1.000001f - normalizedDepth) - curveOffset), 1);
            LARP_PRECISE float skyR = mad((product(mieSample.x, mie) + product(rayleighSample.x,
                rayleigh)), horizon, multipleScatter.x);
            LARP_PRECISE float skyG = mad((product(mieSample.y, mie) + product(rayleighSample.y,
                rayleigh)), horizon, multipleScatter.y);
            LARP_PRECISE float skyB = mad((product(mieSample.z, mie) + product(rayleighSample.z,
                rayleigh)), horizon, multipleScatter.z);
            LARP_PRECISE float curveGain = mad((asfloat(curve.y) - 1.0f), saturate(curveValue), 1.0f);
#ifndef LARP_FAST_REPLACE
            uint4 skyGain = frame.Load4(frameBase + 2592u);
#endif
            uint4 phaseParams = frame.Load4(frameBase + 1152u);
            LARP_PRECISE float radialGain = mad((asfloat(airRange.y) - asfloat(airRange.x)),
                saturate(mad(shellDistance, asfloat(airScale.y), asfloat(airScale.z))), asfloat(airRange.x));
            LARP_PRECISE float airGain = product(product(0.0001f, curveGain), radialGain);

            // Accumulate the three media in order. Density, extinction and
            // the weight for the motion vector have different scales.
            LARP_PRECISE float3 air = product3(airGain, airDensity.xyz);
            LARP_PRECISE float3 extinctionRGB = product3(airGain, airExtinction.xyz);
            LARP_PRECISE float airWeight = max(max(air.x, air.y), air.z);
            LARP_PRECISE float3 cloud = 0, phase = 0, flow = 0;
            LARP_PRECISE float flowWeight = 0, cloudAmount = 0, combinedWeight = airWeight;
            if ((height > 0) & (height < asfloat(cloudParams.x)))
            {
                LARP_PRECISE float cloudU = mad(asfloat(frame.Load4(frameBase + 1008u).x), sampleX, 0.5f);
                LARP_PRECISE float cloudV = mad(asfloat(frame.Load4(frameBase + 1008u).x), sampleY, 0.5f);
                LARP_PRECISE float4 layers = cloudMap.SampleLevel(s2, float3(cloudU, cloudV, height), 0.0f);
                LARP_PRECISE float peakDensity = 0;
                if (any(layers > 0))
                {
#ifndef LARP_FAST_REPLACE
                    LARP_PRECISE float relativeY = (asfloat(eyePosition.y) + sampleY);
                    LARP_PRECISE float relativeX = (asfloat(eyePosition.x) + sampleX);
                    LARP_PRECISE float relativeZ = (asfloat(eyePosition.z) + sampleZ);
#endif
                    uint4 warpParams = frame.Load4(frameBase + 2624u);
#ifdef LARP_FAST_REPLACE
                    float sampleRange = worldDistance;
#else
                    LARP_PRECISE float sampleRange = sqrt(mad(relativeZ, relativeZ,
                        mad(relativeX, relativeX, (relativeY * relativeY))));
#endif
                    LARP_PRECISE float ramp = saturate(product(32.0f, height));
                    LARP_PRECISE float layer0 = product(ramp, layers.x);
                    LARP_PRECISE float layer1 = product(ramp, layers.y);
                    LARP_PRECISE float layer2 = product(ramp, layers.z);
                    LARP_PRECISE float layer3 = product(ramp, layers.w);
                    LARP_PRECISE float warpFade = saturate(mad(sampleRange, asfloat(warpParams.x), asfloat(warpParams.y)));
                    bool useWarp = (0.0f < warpFade);
                    LARP_PRECISE float2 warpXY = 0;
                    if (useWarp)
                    {
                        LARP_PRECISE float3 coord = mad(asfloat(warpParams.z), float3(sampleX, sampleY, sampleZ),
                                                   asfloat(turbulence.xyz));
                        LARP_PRECISE float4 warpSample = noiseMap.SampleLevel(s3, coord, 0);
                        uint4 warpWeights = frame.Load4(frameBase + 2608u);
                        LARP_PRECISE float warp01 = mad(asfloat(warpWeights.x), layer0,
                            product(asfloat(warpWeights.y), layer1));
                        LARP_PRECISE float weightedWarp = mad(asfloat(warpWeights.z),
                            layer2, mad(asfloat(warpWeights.w), layer3, warp01));
                        LARP_PRECISE float warpStrength = product(weightedWarp,
                            (1.0f / ((layer0 + layer1) + (layer2 + layer3))));
                        LARP_PRECISE float warp = product(warpStrength, warpFade);
                        warpXY = float2(product(warpSample.x - 0.5f, warp), product(warpSample.y - 0.5f, warp));
                    }
                    LARP_PRECISE float3 noisePoint = warpXY.xyx + float3(sampleX, sampleY, sampleZ);
                    LARP_PRECISE float3 octave0 = asfloat(frame.Load3(frameBase + 1968));
                    LARP_PRECISE float3 octave1 = asfloat(frame.Load3(frameBase + 1984));
                    LARP_PRECISE float2 noise1 = noiseMap.SampleLevel(s4, mad(asfloat(octaveScale.y),
                        noisePoint, octave1), 0).xy;
                    LARP_PRECISE float2 noise0 = noiseMap.SampleLevel(s4, mad(asfloat(octaveScale.x),
                        noisePoint, octave0), 0).xy;
                    LARP_PRECISE float2 detail = 0.5f;
                    if (sampleRange < abs(asfloat(marchParams.y)))
                    {
                        LARP_PRECISE float3 octave2 = asfloat(frame.Load3(frameBase + 2000));
                        detail = noiseMap.SampleLevel(s4, mad(asfloat(octaveScale.z), noisePoint, octave2), 0).xy;
                    }
                    LARP_PRECISE float3 noiseA = mad(float3(noise0.x, noise1.x, detail.x), 2, -1);
                    LARP_PRECISE float3 noiseB = mad(float3(noise0.y, noise1.y, detail.y), 2, -1);
                    peakDensity = density(frame, frameBase, 0, height, layer0, noiseA, noiseB, peakDensity, false);
                    peakDensity = density(frame, frameBase, 1, height, layer1, noiseA, noiseB, peakDensity, false);
                    peakDensity = density(frame, frameBase, 2, height, layer2, noiseA, noiseB, peakDensity, false);
                    peakDensity = density(frame, frameBase, 3, height, layer3, noiseA, noiseB, peakDensity, false);
                }
                cloudAmount = saturate(peakDensity);
                cloud = product3(asfloat(frame.Load3(frameBase + 848)), cloudAmount);
                LARP_PRECISE float weight = max(max(cloud.x, cloud.y), cloud.z);
                LARP_PRECISE float3 coefficient = asfloat(frame.Load3(frameBase + 944));
                LARP_PRECISE float3 velocityScale = product3(coefficient, weight);
                flowWeight = sqrt(mad(velocityScale.z, velocityScale.z,
                    mad(velocityScale.x, velocityScale.x, velocityScale.y * velocityScale.y)));
                extinctionRGB = mad(coefficient, cloudAmount, extinctionRGB);
                flow = product3(flowWeight, -asfloat(frame.Load3(frameBase + 1952)));
                combinedWeight = weight + airWeight;
                phase = product3(asfloat(frame.Load3(frameBase + 656)), weight);
            }

            // March toward the light while the cloud sample is live. This keeps
            // the later terrain and shadow terms out of the inner loop.
            LARP_PRECISE float3 lightTransmission = 1;
            if (cloudAmount > 0)
            {
                LARP_PRECISE float tapLimit = product(8.0f, saturate((product(0.0002f, -sampleDistance) + 1.0f)));
                LARP_PRECISE float tapCount = product(tapLimit, sqrt(max(max(transmission.x,
                    transmission.y), transmission.z)));
                int lightSamples = int(max(4.0f, tapCount));
                LARP_PRECISE float previousStep = 0;
                LARP_PRECISE float3 sunStep = asfloat(frame.Load3(frameBase + 1184));
                [loop] for (int i = 0; i < lightSamples; ++i)
                {
                    if (i == 4096) return;
                    LARP_PRECISE float t = product(0.5f + float(i), 1 / float(lightSamples));
                    LARP_PRECISE float distanceToLight = product(500, t * t);
                    LARP_PRECISE float3 pointOnRay = mad(sunStep, distanceToLight, float3(sampleX, sampleY, sampleZ));
                    LARP_PRECISE float3 relative = float3(pointOnRay.xy - asfloat(sliceParams.zw),
                        asfloat(shell.z) + pointOnRay.z);
                    LARP_PRECISE float radius = sqrt(mad(relative.z, relative.z,
                        mad(relative.x, relative.x, relative.y * relative.y)));
                    LARP_PRECISE float h = saturate(product((radius - asfloat(shell.z)) - asfloat(layerBounds.x),
                        asfloat(layerBounds.z)));
                    LARP_PRECISE float3 extinction = 0;
                    if ((h > 0) & (h < 1))
                    {
                        LARP_PRECISE float2 st = mad(asfloat(frame.Load(frameBase + 1008)), pointOnRay.xy, 0.5f);
                        LARP_PRECISE float4 amount = cloudMap.SampleLevel(s2, float3(st, h), 0);
                        LARP_PRECISE float d = 0;
                        if (any(amount > 0))
                        {
                            LARP_PRECISE float3 offsetA = asfloat(frame.Load3(frameBase + 1968));
                            LARP_PRECISE float3 offsetB = asfloat(frame.Load3(frameBase + 1984));
                            LARP_PRECISE float2 a = noiseMap.SampleLevel(s4,
                                mad(asfloat(octaveScale.x), pointOnRay, offsetA), 2).xy;
                            LARP_PRECISE float2 b = noiseMap.SampleLevel(s4,
                                mad(asfloat(octaveScale.y), pointOnRay, offsetB), 2).xy;
                            LARP_PRECISE float3 noiseA = float3(mad(float2(a.x, b.x), 2, -1), 0);
                            LARP_PRECISE float3 noiseB = float3(mad(float2(a.y, b.y), 2, -1), 0);
                            LARP_PRECISE float ramp = saturate(product(32, h));
                            [unroll] for (uint j = 0; j < 4; ++j)
                                d = density(frame, frameBase, j, h, product(ramp, amount[j]), noiseA, noiseB, d, true);
                        }
                        extinction = product3(asfloat(frame.Load3(frameBase + 944)), saturate(d));
                    }
                    LARP_PRECISE float step = product(-1.442695f, distanceToLight - previousStep);
                    lightTransmission = product3(exp2(product3(step, extinction)), lightTransmission);
                    if (any(lightTransmission == 0)) break;
                    previousStep = distanceToLight;
                }
            }

            LARP_PRECISE float3 ground = 0;
            LARP_PRECISE float groundWeight = 0, noiseWidth = 0, noiseLevel = 0, visibility = 1;
            if (asfloat(view.Load(viewBase + 1756u)) > sampleZ)
            {
                uint4 distortion = frame.Load4(frameBase + 2624u);
                LARP_PRECISE float distortionFade = saturate(mad(sampleDepth, asfloat(distortion.x), asfloat(distortion.y)));
                LARP_PRECISE float amplitude = product(asfloat(frame.Load4(frameBase + 1968u).w), distortionFade);
                LARP_PRECISE float shiftX;
                LARP_PRECISE float shiftY;
                if (amplitude > 0)
                {
                    uint4 noiseOffset = frame.Load4(frameBase + 2032u);
                    LARP_PRECISE float noiseU = mad(asfloat(frame.Load4(frameBase + 2640u).z),
                        sampleX, asfloat(noiseOffset.x));
                    LARP_PRECISE float noiseV = mad(asfloat(frame.Load4(frameBase + 2640u).z),
                        sampleY, asfloat(noiseOffset.y));
                    LARP_PRECISE float noiseW = mad(asfloat(frame.Load4(frameBase + 2640u).z),
                        sampleZ, asfloat(noiseOffset.z));
                    LARP_PRECISE float4 displacement = noiseMap.SampleLevel(s3, float3(noiseU, noiseV, noiseW), 0.0f);
                    shiftX = product((-0.5f + displacement.x), amplitude);
                    shiftY = product((-0.5f + displacement.y), amplitude);
                }
                else
                {
                    shiftX = 0.0f;
                    shiftY = 0.0f;
                }
                LARP_PRECISE float shiftedZ = (shiftX + sampleZ);
                uint4 groundScale = frame.Load4(frameBase + 528u);
                uint4 groundOffset = frame.Load4(frameBase + 544u);
                LARP_PRECISE float groundU = mad(asfloat(groundScale.x), (shiftX + sampleX), asfloat(groundOffset.x));
                LARP_PRECISE float groundV = mad((shiftY + sampleY), -(asfloat(groundScale.y)),
                    (1.0f - asfloat(groundOffset.y)));
                LARP_PRECISE float invFalloff = (1.0f / (1e-07f + asfloat(frame.Load4(frameBase + 2672u).w)));
                LARP_PRECISE float4 terrain = terrainMap.SampleLevel(s5, float2(groundU, groundV), 0.0f);
                bool below = (sampleZ < (terrain.y - asfloat(frame.Load4(frameBase + 2864u).x)));
                visibility = below ? 0 : 1;
                if (asfloat(camera.Load(cameraBase + 56)) < distanceAlongRay)
                    boundary = (shiftedZ < terrain.y) & (terrain.y > 0) ? 1 : 0;
                LARP_PRECISE float amount = product(saturate(product(terrain.x - shiftedZ, invFalloff)), terrain.z);
                if (amount > 0)
                {
                    ground = product3(asfloat(frame.Load3(frameBase + 816)), amount);
                    groundWeight = max(max(ground.x, ground.y), ground.z);
                    extinctionRGB = mad(asfloat(frame.Load3(frameBase + 912)), amount, extinctionRGB);
                    LARP_PRECISE float2 noise = asfloat(frame.Load2(frameBase + 720));
                    noiseWidth = product(noise.y, groundWeight);
                    noiseLevel = product(noise.x, groundWeight);
                    phase = mad(asfloat(frame.Load3(frameBase + 624)), groundWeight, phase);
                }
            }

            LARP_PRECISE float mediumWeight = groundWeight + combinedWeight;
            LARP_PRECISE float phaseWeight = mad(asfloat(phaseParams.y), groundWeight,
                product(asfloat(phaseParams.x), airWeight));
            uint4 noiseParams = frame.Load4(frameBase + 496u);
            uint4 noiseStep = frame.Load4(frameBase + 512u);
            LARP_PRECISE float driftWeight = product(asfloat(noiseStep.w), groundWeight);
            bool hasMedium = (0.0f < mediumWeight);
            LARP_PRECISE float inverseWeight = (hasMedium ? (1.0f / mediumWeight) : groundWeight);
            LARP_PRECISE float unitWeight = (hasMedium ? product(inverseWeight, mediumWeight) : 1.0f);
            LARP_PRECISE float drift = (hasMedium ? product(inverseWeight, driftWeight) : driftWeight);
            LARP_PRECISE float threshold = (hasMedium ? product(inverseWeight, noiseLevel) : noiseLevel);
            LARP_PRECISE float transitionWidth = (hasMedium ? product(inverseWeight, noiseWidth) : noiseWidth);
            LARP_PRECISE float phaseAmplitude = (hasMedium ? product(inverseWeight, phase.x) : phase.x);
            LARP_PRECISE float phaseU = (hasMedium ? product(inverseWeight, phase.y) : phase.y);
            LARP_PRECISE float phaseTint = (hasMedium ? product(inverseWeight, phase.z) : phase.z);
            LARP_PRECISE float noiseFade = saturate(mad(asfloat(noiseParams.x), distanceAlongRay, asfloat(noiseParams.y)));

            // Two offset noise taps modulate both the ground term and extinction.
            if ((noiseFade < 1) & ((transitionWidth > 0) | (transitionWidth < 0)) & ((threshold > 0) | (threshold < 0)))
            {
                uint4 frequency = frame.Load4(frameBase + 480u);
                LARP_PRECISE float3 coord = product3(asfloat(frequency.zzw), float3(sampleX, sampleY, sampleZ));
                LARP_PRECISE float3 motion = product3(asfloat(noiseStep.xyz), drift);
                uint sequence = noiseParams.z * 3;
                LARP_PRECISE float time = asfloat(noiseParams.w);
                LARP_PRECISE float3 first = mad(patternOffset(sequence + 4), drift, mad(coord, 4, -product3(time, motion)));
                LARP_PRECISE float3 second = mad(patternOffset(sequence + 7), drift,
                    mad(coord, 4, -product3(time - 1, motion)));
                LARP_PRECISE float4 firstNoise = groundNoise.SampleLevel(s4, first, 0);
                LARP_PRECISE float4 secondNoise = groundNoise.SampleLevel(s4, second, 0);
                LARP_PRECISE float difference = mad(asfloat(noiseParams.w),
                    (secondNoise.x - firstNoise.x), (firstNoise.x - threshold));
                LARP_PRECISE float fraction = saturate(product(difference, (1.0f / transitionWidth)));
                LARP_PRECISE float fraction2 = (fraction * fraction);
                LARP_PRECISE float cubic = ((-2.0f * fraction) + 3.0f);
                LARP_PRECISE float modulation = mad(mad(-fraction2, cubic, 1.0f), noiseFade, product(fraction2, cubic));
                extinctionRGB = product3(modulation, extinctionRGB);
                ground = product3(modulation, ground);
            }

#ifdef LARP_FAST_REPLACE
            float worldX = sampleDepth * rayX;
            float worldY = sampleDepth * rayY;
            float worldZ = sampleDepth * rayZ;
#else
            LARP_PRECISE float worldX = (asfloat(eyePosition.x) + sampleX);
            LARP_PRECISE float worldY = (asfloat(eyePosition.y) + sampleY);
            LARP_PRECISE float worldZ = (asfloat(eyePosition.z) + sampleZ);
#endif
            uint4 mapX = shadow.Load4(shadowBase + 528u);
            uint4 mapY = shadow.Load4(shadowBase + 544u);
            uint4 mapZ = shadow.Load4(shadowBase + 560u);
#ifdef LARP_FAST_REPLACE
            float3 world = float3(worldX, worldY, worldZ);
            float mapU = asfloat(mapX.w) + dot(asfloat(mapX.xyz), world);
            float mapV = asfloat(mapY.w) + dot(asfloat(mapY.xyz), world);
            float mapDepth = asfloat(mapZ.w) + dot(asfloat(mapZ.xyz), world);
#else
            LARP_PRECISE float mapXY0 = mad(asfloat(mapX.y), worldY, product(asfloat(mapX.x), worldX));
            LARP_PRECISE float mapXY1 = mad(asfloat(mapY.y), worldY, product(asfloat(mapY.x), worldX));
            LARP_PRECISE float mapXY2 = mad(asfloat(mapZ.y), worldY, product(asfloat(mapZ.x), worldX));
            LARP_PRECISE float mapU = (asfloat(mapX.w) + mad(asfloat(mapX.z), worldZ, mapXY0));
            LARP_PRECISE float mapV = (asfloat(mapY.w) + mad(asfloat(mapY.z), worldZ, mapXY1));
#endif
            LARP_PRECISE float centeredU = mad(mapU, 2.0f, -1.0f);
            LARP_PRECISE float centeredV = mad(mapV, 2.0f, -1.0f);
            LARP_PRECISE float edgeFade;
            LARP_PRECISE float mapBias;
            LARP_PRECISE float mapScale;
            LARP_PRECISE float mapLimit;
            if (!((abs(centeredV) > 1) | (abs(centeredU) > 1)))
            {
                LARP_PRECISE float4 mapSample = opticalMap.SampleLevel(s0, float2(mapU, mapV), 1.0f);
                LARP_PRECISE float mapExtent = max(abs(centeredU), abs(centeredV));
                edgeFade = saturate(product(10.0f, (-0.9f + mapExtent)));
                mapBias = mapSample.x;
                mapScale = mapSample.y;
                mapLimit = mapSample.z;
            }
            else
            {
                edgeFade = 1.0f;
                mapBias = 0.0f;
                mapScale = 0.0f;
                mapLimit = 0.0f;
            }
#ifdef LARP_FAST_REPLACE
            float opticalDepth = mad(mapScale, mapDepth, -mapBias);
#else
            LARP_PRECISE float opticalDepth = mad(mapScale, (asfloat(mapZ.w) + mad(asfloat(mapZ.z),
                worldZ, mapXY2)), -mapBias);
#endif
            uint4 shadowCurve = frame.Load4(frameBase + 1088u);
            uint4 shadowFade = frame.Load4(frameBase + 2960u);
            LARP_PRECISE float shadowValue = (asfloat(shadowCurve.y) + exp2(product(-1.442695f,
                min(mapLimit, max(0.0f, opticalDepth)))));
            LARP_PRECISE float fadeByDistance = saturate(mad(distanceAlongRay, asfloat(shadowFade.z), asfloat(shadowFade.w)));
#ifndef LARP_FAST_REPLACE
            bool skipShadow = (shadow.Load4(shadowBase + 48u).w == 0u);
#endif
            LARP_PRECISE float shadowClamp = saturate(shadowValue);
            LARP_PRECISE float fadedWeight = product(fadeByDistance, unitWeight);
            LARP_PRECISE float shadowMix = mad((asfloat(shadowCurve.z) - shadowClamp), edgeFade, shadowClamp);
            LARP_PRECISE float3 sunVisibility = 1;
            LARP_PRECISE float3 localVisibility = skipShadow ? fadedWeight : unitWeight;
            if (!skipShadow & (asfloat(shadowParams.z) > sampleDistance))
            {
                Cascades c;
                c.limit = 0.5f - (asfloat(shadow.Load(shadowBase + 376)) + asfloat(shadow.Load(shadowBase + 376)));
                c.useDepth = shadow.Load(shadowBase + 452) != 0;
                c.useFirst = view.Load(viewBase + 1324) == asuint(1.0f);
                [unroll] for (uint level = 0; level < 4; ++level)
                {
                    c.scale[level] = asfloat(shadow.Load3(shadowBase + 144 + 16 * level));
                    c.offset[level] = asfloat(shadow.Load3(shadowBase + 208 + 16 * level));
                }
                LARP_PRECISE float3 axisX = asfloat(shadow.Load3(shadowBase));
                LARP_PRECISE float3 axisY = asfloat(shadow.Load3(shadowBase + 16));
                LARP_PRECISE float3 axisZ = asfloat(shadow.Load3(shadowBase + 32));
#ifdef LARP_FAST_REPLACE
                float weight = shadowRayWeight;
#else
                LARP_PRECISE float3 direction = -asfloat(sun.Load3(sunBase + 272));
                LARP_PRECISE float cosine = mad(unitZ, direction.z, mad(unitX, direction.x, product(unitY, direction.y)));
                LARP_PRECISE float angle = mad(mad(cosine * cosine, -0.698131f, -0.872664f), cosine, 1.5707964f);
                LARP_PRECISE float weight = saturate(product(0.31830987f, -angle) + 1);
                LARP_PRECISE float countRange = asfloat(cloudParams.y) - 2;
#endif
                LARP_PRECISE float fade = saturate(product(0.071428575f, distanceAlongRay - 16));
                LARP_PRECISE float count = max(1, round(mad(mad(-weight, countRange, -1), fade, mad(weight, countRange, 2))));
                Projection center = project(c, lightSpace(float3(worldX, worldY, worldZ), axisX, axisY, axisZ));
                sunVisibility = unitWeight;
                if (count > 1)
                {
                    LARP_PRECISE float3 ray = float3(rayX, rayY, rayZ);
#ifdef LARP_FAST_REPLACE
                    float3 start = distanceAlongRay * ray;
                    float3 finish = (stepLength + distanceAlongRay) * ray;
#else
                    LARP_PRECISE float3 eye = asfloat(eyePosition.xyz);
                    LARP_PRECISE float3 negativeEye = float3(eyeX, eyeY, eyeZ);
                    LARP_PRECISE float3 start = eye + mad(distanceAlongRay, ray, negativeEye);
                    LARP_PRECISE float3 finish = eye + mad(stepLength + distanceAlongRay, ray, negativeEye);
#endif
                    LARP_PRECISE float3 p = lightSpace(start, axisX, axisY, axisZ);
                    LARP_PRECISE float3 delta = lightSpace(finish, axisX, axisY, axisZ) - p;
                    LARP_PRECISE float invCount = 1 / count;
                    LARP_PRECISE float endTap = (jitter - 1) + count;
                    LARP_PRECISE float3 firstPoint = mad(product(jitter, invCount), delta, p);
                    Projection first = project(c, firstPoint);
                    if (inside(first))
                    {
                        Projection last = project(c, mad(product(endTap, invCount), delta, p));
                        LARP_PRECISE float3 tint = shadowTint(center, shadowDepth, shadowColors);
                        LARP_PRECISE float sum = compareShadow(first.coord, shadowMap);
                        LARP_PRECISE float span = count - 1;
                        LARP_PRECISE float3 projectedStep = last.coord - first.coord;
                        projectedStep.y = product(0.25f, last.row - first.row);
                        LARP_PRECISE float3 stride = product3(delta, product(endTap - jitter, invCount));
                        // Interpolate after projection only for a single cascade.
                        [loop] for (uint tap = 1; float(tap) < span; ++tap)
                        {
                            if (tap > 4096) return;
                            LARP_PRECISE float t = product(float(tap), 1 / span);
                            LARP_PRECISE float3 q;
                            if (first.level == last.level)
                                q = mad(t, projectedStep, first.coord);
                            else
                                q = project(c, mad(t, stride, firstPoint)).coord;
                            sum = compareShadow(q, shadowMap) + sum;
                        }
                        sum = compareShadow(last.coord, shadowMap) + sum;
                        sunVisibility = product3(product(sum, invCount), tint);
                    }
                }
                else if (inside(center))
                {
                    LARP_PRECISE float2 bounds = shadowBounds.SampleLevel(s6, center.coord.xy, 0).xy;
                    sunVisibility = 0;
                    if (center.coord.z <= bounds.y)
                    {
                        sunVisibility = shadowTint(center, shadowDepth, shadowColors);
                        if (center.coord.z >= bounds.x)
                            sunVisibility = product3(compareShadow(center.coord, shadowMap), sunVisibility);
                    }
                }
                localVisibility = sunVisibility.yxz;
            }

            uint2 depthScale = volume.Load2(volumeBase + 1024u);
            uint4 ambientParams = volume.Load4(volumeBase + 1996u);
            LARP_PRECISE float ambientU = mad(asfloat(ambientParams.z), worldX, asfloat(ambientParams.x));
            LARP_PRECISE float ambientV = mad(asfloat(ambientParams.z), worldY, asfloat(ambientParams.y));
            LARP_PRECISE float4 upperSky = skyUpper.SampleLevel(s0, float3(ambientU, ambientV, 0.0f), 0.0f);
            LARP_PRECISE float4 lowerSky = skyLower.SampleLevel(s0, float3(ambientU, ambientV, 0.0f), 0.0f);
            uint4 lightColor = light.Load4(lightBase + 144u);
#ifdef LARP_FAST_REPLACE
            // Map nonpositive altitudes to the bottom of the profile.
            float profileU = sqrt(sqrt(max(0.0f, 0.000125f * sampleZ)));
            float4 lightProfile = altitudeMap.SampleLevel(s0, profileU, 0);
#else
            LARP_PRECISE float4 lightProfile = altitudeMap.SampleLevel(s0, exp2(product(0.25f,
                log2(product(0.000125f, sampleZ)))), 0.0f);
#endif
            uint4 illumination = frame.Load4(frameBase + 1104u);
            LARP_PRECISE float scaledZ = product(asfloat(frame.Load4(frameBase + 2144u).w), sampleZ);
            LARP_PRECISE float heightBlend = saturate(scaledZ);
            // Interpolate the two sky layers before applying the view-volume fade.
            LARP_PRECISE float intensity = asfloat(exposure.Load(exposureBase + 8));
            LARP_PRECISE float3 lower = product3(intensity, product3(0.88622755f, lowerSky.xyz));
            LARP_PRECISE float3 change = product3(intensity, product3(0.88622755f, upperSky.xyz - lowerSky.xyz));
            LARP_PRECISE float3 ambient = mad(change, heightBlend, lower);
            LARP_PRECISE float3 indirect = product3(ambient, unitWeight);
            LARP_PRECISE float3 incident = product3(asfloat(illumination.xyz), lightProfile.xyz);
            LARP_PRECISE float3 shadowFactor = mad(asfloat(shadowParams.w), localVisibility.yxz - fadedWeight, fadedWeight);
            LARP_PRECISE float sliceDepth = product(asfloat(depthScale.x),
                log2(mad(asfloat(depthScale.y), sampleDistance, 1)));
            LARP_PRECISE float indirectLength = sqrt(mad(indirect.z, indirect.z,
                mad(indirect.x, indirect.x, indirect.y * indirect.y)));
            if (sliceDepth < 1)
            {
                LARP_PRECISE float z = max(0, sliceDepth - 1 / float(volume.Load(volumeBase + 1012)));
                LARP_PRECISE float blend = saturate(product(19.999996f, sliceDepth - 0.95f));
                LARP_PRECISE float3 sampleRGB = ambientMap.SampleLevel(s0, float3(uv, z), 0).xyz;
                LARP_PRECISE float3 irradiance = max(0, product3(0.88622755f, sampleRGB));
                LARP_PRECISE float gain = asfloat(exposure.Load(exposureBase));
                indirect = product3(mad(mad(-gain, irradiance, ambient), blend, product3(gain, irradiance)), unitWeight);
            }
            LARP_PRECISE float3 background = product3(product(asfloat(frame.Load(frameBase + 2584)), visibility), indirect);
            LARP_PRECISE float3 cloudLight = 0;
            if (cloudAmount > 0)
            {
                LARP_PRECISE float2 st = mad(asfloat(frame.Load(frameBase + 1008)), float2(sampleX, sampleY), 0.5f);
                cloudLight = product3(intensity, cloudLighting.SampleLevel(s2, float3(st, height), 0).xyz);
            }

            uint4 groundParams = frame.Load4(frameBase + 2368u);
            LARP_PRECISE float groundPeak = mad(asfloat(groundParams.z), max(max(ground.x, ground.y), ground.z), -1.0f);
            LARP_PRECISE float g = product(saturate(product(groundPeak, -2.0f)),
                (hasMedium ? product(inverseWeight, phaseWeight) : phaseWeight));
#ifdef LARP_FAST_REPLACE
            float groundPhase = 0.07957747f * mad(-g, g, 1.0f) *
                inversePhasePower(mad(minusTwiceCos, g, mad(g, g, 1.0f)));
#else
            LARP_PRECISE float logPhase = product(1.5f, log2(mad(minusTwiceCos, g, mad(g, g, 1.0f))));
            LARP_PRECISE float groundPhase = product(0.07957747f, product(mad(-g, g, 1.0f), (1.0f / exp2(logPhase))));
#endif
            LARP_PRECISE float3 phaseColor = 0;
            if (phaseAmplitude > 0)
                phaseColor = product3(phaseMap.SampleLevel(s0, float2(product(0.3125f,
                    phaseU), saturate(lookupV)), 0).xyz, phaseAmplitude);
            if (phaseTint > 0)
            {
#ifdef LARP_FAST_REPLACE
                float3 tint = tintGain * phaseSample.xyz * phaseTint;
#else
                LARP_PRECISE float3 tint = product3(product3(asfloat(facingSun ? phaseGain.x : phaseGain.y),
                    phaseSample.xyz), phaseTint);
#endif
                phaseColor = mad(tint, saturate(product(1.25f, height)), phaseColor);
            }
            LARP_PRECISE float phaseBlend = saturate((shadowMix - 0.5f) * 2);
            LARP_PRECISE float lobe = product(visibility, product(asfloat(shadowParams.y), shadowPhase));
            LARP_PRECISE float3 direct = product3(asfloat(light.Load(lightBase + 240)),
                product3(product3(shadowFactor, shadowMix), incident));
            LARP_PRECISE float3 bounce = product3(asfloat(lightColor.xyz), product3(product3(lobe,
                shadowFactor), indirectLength));
            LARP_PRECISE float bounceScale = mad(0.5f, 1 - shadowMix, shadowMix);
            LARP_PRECISE float3 cloudSource = 0;
            if (cloudAmount > 0)
            {
                LARP_PRECISE float3 delta = lightTransmission - 0.01f;
                LARP_PRECISE float3 through = saturate(product3(1.010101f, delta));
                LARP_PRECISE float fog = (shadowClamp - 0.1f) + product(saturate(1 - shadowValue), edgeFade);
                LARP_PRECISE float coverage = saturate(product(1.1111112f, fog));
                LARP_PRECISE float peak = max(max(cloud.x, cloud.y), cloud.z);
                LARP_PRECISE float3 fill = mad(0.5f, saturate(product3(-delta, 1.010101f) + 1), through);
                LARP_PRECISE float3 slope = asfloat(frame.Load3(frameBase + 2080));
                LARP_PRECISE float3 offset = asfloat(frame.Load3(frameBase + 2096));
                LARP_PRECISE float3 response = saturate(mad(peak, slope, offset));
                LARP_PRECISE float3 diffuse = mad(abs(asfloat(illumination.w)), mad(coverage, sunVisibility, -1), 1);
                LARP_PRECISE float3 attenuation = mad(0.75f, mad(-diffuse, through, 1), product3(diffuse, through));
                LARP_PRECISE float phaseTerm = mad(0.31830987f, response.y, product(response.x, cloudPhase));
                LARP_PRECISE float3 beam = product3(product3(product3(asfloat(lightColor.w), incident), through),
                    phaseTerm + product3(phaseBlend, phaseColor));
                LARP_PRECISE float3 lit = mad(beam, product3(coverage, sunVisibility), product3(fill, bounce));
                cloudSource = mad(product3(response.z, cloudLight), attenuation, lit);
            }

            uint4 localGain = frame.Load4(frameBase + 2176u);
            uint4 localUV = frame.Load4(frameBase + 2224u);
            uint4 localRange = frame.Load4(frameBase + 2240u);
            uint4 radial = frame.Load4(frameBase + 2256u);
            LARP_PRECISE float lodDepth = product(sampleZ, (1.0f / asfloat(frame.Load4(frameBase + 2208u).z)));
            LARP_PRECISE float2 texCoord = mad(asfloat(localUV.zw), float2(sampleX, sampleY), asfloat(localUV.xy));
            LARP_PRECISE float mip = max(0, asfloat(groundParams.w) + (1 + log2(lodDepth)));
            LARP_PRECISE float4 localSample = localMap.SampleLevel(s5, texCoord, mip);
            uint4 vertical = frame.Load4(frameBase + 2192u);
            uint4 localBias = frame.Load4(frameBase + 2880u);
#ifndef LARP_FAST_REPLACE
            LARP_PRECISE float worldDistance = sqrt(mad(worldZ, worldZ, mad(worldX, worldX, (worldY * worldY))));
#endif
            LARP_PRECISE float verticalFade = saturate((1.0f - mad(asfloat(vertical.z), sampleZ, asfloat(vertical.y))));
            LARP_PRECISE float localFade = mad((asfloat(localRange.w) - asfloat(localRange.z)),
                saturate(mad(worldDistance, asfloat(localRange.x), asfloat(localRange.y))), asfloat(localRange.z));
            LARP_PRECISE float localScale = exp2(product(asfloat(vertical.w), log2(verticalFade)));
            LARP_PRECISE float localR = product(localScale, mad(asfloat(localGain.x), localSample.x, asfloat(localBias.y)));
            LARP_PRECISE float localG = product(localScale, mad(asfloat(localGain.y), localSample.y, asfloat(localBias.z)));
            LARP_PRECISE float localB = product(localScale, mad(asfloat(localGain.z), localSample.z, asfloat(localBias.w)));
            LARP_PRECISE float radialFade;
            if (asfloat(radial.z) != -1)
            {
                LARP_PRECISE float dy = (sampleY - asfloat(radial.y));
                LARP_PRECISE float dx = (sampleX - asfloat(radial.x));
                LARP_PRECISE float radialDistance = mad(asfloat(radial.z), sqrt(mad(dx, dx, (dy * dy))), -(asfloat(radial.w)));
                LARP_PRECISE float radialT = saturate(product(radialDistance, (1.0f / (1.0f - asfloat(radial.w)))));
                radialFade = mad((radialT * radialT), ((-2.0f * radialT) + 3.0f), 0.0001f);
            }
            else
            {
                radialFade = 1.0f;
            }
#ifdef LARP_FAST_REPLACE
            uint4 skyGain = frame.Load4(frameBase + 2592u);
#endif
            LARP_PRECISE float3 local = product3(product3(float3(localR, localG, localB), localFade), radialFade);
            LARP_PRECISE float3 scaledSky = product3(product3(product3(asfloat(skyGain.xyz),
                float3(skyR, skyG, skyB)), airGain), shadowFactor);
            LARP_PRECISE float skyBlend = saturate(product(1.3333334f, shadowMix - 0.25f));
            LARP_PRECISE float occlusion = skipShadow ? unitWeight : 1;
            LARP_PRECISE float3 localTerm = mad(occlusion, local, product3(direct, mad(phaseBlend, phaseColor, groundPhase)));
            LARP_PRECISE float3 airTerm = mad(product3(local, visibility), occlusion,
                product3(asfloat(skyGain.w), background));
            LARP_PRECISE float3 groundTerm = mad(localTerm, visibility, background + product3(bounce, bounceScale));
            LARP_PRECISE float ceiling = asfloat(view.Load(viewBase + 1224));
            LARP_PRECISE float3 skyTerm = product3(scaledSky, skyBlend);
            skyTerm = float3(median(skyTerm.x, 0, ceiling), median(skyTerm.y, 0, ceiling), median(skyTerm.z, 0, ceiling));
            LARP_PRECISE float3 source = mad(groundTerm, ground, mad(airTerm, air, product3(cloudSource, cloud)));
            LARP_PRECISE float3 lightingRGB = mad(product3(skyTerm, visibility), occlusion, source);
            LARP_PRECISE float3 combined = (cloud + air) + ground;
            LARP_PRECISE float samplePeak = max(max(combined.x, combined.y), combined.z);

            // Integrate the material crossing independently of the full step.
            LARP_PRECISE float nextDistance = stepLength + distanceAlongRay;
            LARP_PRECISE float3 invExtinction = 1 / max(1e-6f, extinctionRGB);
            if ((distanceAlongRay < materialDepth) & (materialDepth < nextDistance))
            {
                LARP_PRECISE float span = product(-1.442695f, materialDepth - distanceAlongRay);
                LARP_PRECISE float3 factor = exp2(product3(span, extinctionRGB));
                LARP_PRECISE float3 added = product3(product3(1 - factor, lightingRGB), invExtinction);
                materialScatter = mad(added, transmission, scatter);
                materialTransmission = product3(factor, transmission);
                crossedMaterial = true;
            }

            LARP_PRECISE float3 attenuation = exp2(product3(product(-1.442695f, stepLength), extinctionRGB));
            LARP_PRECISE float3 increment = product3(product3(1 - attenuation, lightingRGB), invExtinction);
            scatter = mad(increment, transmission, scatter);
            transmission = product3(attenuation, transmission);
            LARP_PRECISE float contribution = max(1e-12f, max(max(increment.x, increment.y), increment.z));
            weightedDepth = mad(contribution, distanceAlongRay, weightedDepth);
            totalWeight = contribution + totalWeight;
            LARP_PRECISE float3 motion = flowWeight > 0 ? product3(flow, 1 / flowWeight) : 0;
            weightedMotion = mad(motion, contribution, weightedMotion);
            LARP_PRECISE float squared = transmission.x * transmission.x;
            filteredDepth = mad(squared * squared, distanceAlongRay - filteredDepth, filteredDepth);

            // The first span starts at zero even if nearDepth was clipped.
            if (writeVolume)
            {
                LARP_PRECISE float invRange = 1 / asfloat(volume.Load(volumeBase + 576));
                int begin = sliceFor(previousSliceDepth, invRange, asfloat(sliceParams.xy));
                int end = sliceFor(nextDistance, invRange, asfloat(sliceParams.xy));
                if (!storeSlices(volumeScatter, volumeThroughput, cell, begin, end, end, scatter, transmission)) return;
            }
            previousSliceDepth = nextDistance;
            if (!(nextDistance > densityLimit.x))
                maxDensity = max(maxDensity, samplePeak);
            distanceAlongRay = nextDistance;
            steps += 1;
            // Keep the ordered comparisons for NaNs. The translation aborts
            // after 4096 continuing steps, before the native 10000-step cap.
            if (all(cutoff >= transmission) | (nextDistance > farDepth) | (boundary > 0) | (boundary < 0))
                break;
            if (iteration == 4095) return;

            // Limit the next step by the remaining distance in the depth grid.
            LARP_PRECISE float stepFraction = saturate(product(nextDistance, 1 / asfloat(limits.w)));
            uint nextBudget;
            LARP_PRECISE float nextStep;
            if (1.0f > stepFraction)
            {
#ifdef LARP_FAST_REPLACE
                uint3 stepParams = frame.Load3(frameBase + 2448u);
#endif
                uint4 gridParams = frame.Load4(frameBase + 2464u);
                uint4 gridSize = frame.Load4(frameBase + 2480u);
                LARP_PRECISE float rows = float(gridSize.y);
                LARP_PRECISE float columns = float(gridSize.x);
                LARP_PRECISE float slices = float(gridSize.z);
                LARP_PRECISE float gridDepth = product(asfloat(gridParams.w),
                    log2(mad(asfloat(gridParams.z), nextDistance, 1.0f)));
                LARP_PRECISE float4 stepMask = stepMap.SampleLevel(s0, float3(uvX, uvY, gridDepth), 0.0f);
                uint gridY = uint(int(min((-1.0f + rows), floor(product(rows, uvY)))));
                uint gridX = uint(int(min((-1.0f + columns), floor(product(columns, uvX)))));
                LARP_PRECISE float stepRange = mad(mad(stepFraction, (asfloat(stepParams.y) - 1.0f),
                    1.0f), asfloat(stepParams.x), -0.1f);
                uint gridZ = uint(int(min((-1.0f + slices), floor(product(slices, gridDepth)))));
                LARP_PRECISE float opacity = (1.0f - max(max(transmission.x, transmission.y), transmission.z));
                LARP_PRECISE float4 stepDepth = stepBounds[uint3(gridX, gridY, gridZ)];
                LARP_PRECISE float sliceOffset = product(asfloat(frame.Load4(frameBase + 2496u).z), float(int(gridZ)));
                LARP_PRECISE float stepFade = product(asfloat(gridParams.y),
                    (-1.0f + exp2(product(asfloat(gridParams.x), nextDistance))));
                LARP_PRECISE float depthOffset = mad((-1.0f + exp2(product(asfloat(gridSize.w),
                    sliceOffset))), -(asfloat(frame.Load4(frameBase + 2512u).x)), nextDistance);
                LARP_PRECISE float budgetCost = saturate(mad(-(saturate((1.0f - asfloat(stepBudget)))),
                    stepFraction, stepMask.x));
                LARP_PRECISE float proposed = product(mad((asfloat(stepParams.z) - 1.0f),
                    budgetCost, 1.0f), mad(saturate(stepFade), stepRange, 0.1f));
                LARP_PRECISE float available = product(mad(0.1f, opacity, 1.0f), (stepDepth.x - max(0.0f, depthOffset)));
                nextBudget = asuint(max(0.0f, (asfloat(stepBudget) - budgetCost)));
                nextStep = min(proposed, available);
            }
            else
            {
                nextBudget = stepBudget;
                nextStep = stepLength;
            }
            stepBudget = nextBudget;
            stepLimit = max(0.1f, nextStep);
        }
    }

    if (writeVolume)
    {
        LARP_PRECISE float invRange = 1 / asfloat(volume.Load(volumeBase + 576));
        int begin = sliceFor(previousSliceDepth, invRange, asfloat(sliceParams.xy));
        if (begin < 68)
        {
            int last = sliceFor(farDepth, invRange, asfloat(sliceParams.xy));
            if (!storeSlices(volumeScatter, volumeThroughput, cell, begin, 68, last,
                             scatter, transmission))
                return;
        }
    }

    LARP_PRECISE float scale = scaleForCutoff(1 / (1 - cutoff));
    transmission = saturate(product3(scale, transmission - cutoff));
    LARP_PRECISE float motionWeight = totalWeight;
    LARP_PRECISE float2 fade = asfloat(frame.Load2(frameBase + 2576));
    if ((asfloat(camera.Load(cameraBase + 56)) < distanceAlongRay) & (boundary > 0))
    {
        LARP_PRECISE float2 offset = asfloat(view.Load2(viewBase + 1772));
        LARP_PRECISE float2 extent = asfloat(view.Load2(viewBase + 1760));
        LARP_PRECISE float2 uv = mad(extent, mad(distanceAlongRay, directionWS.xy, negativeOrigin.xy), offset);
        LARP_PRECISE float3 light = product3(asfloat(exposure.Load(exposureBase + 8)), skyMap.SampleLevel(s0, uv, 0).xyz);
        LARP_PRECISE float weight = max(max(light.x, light.y), light.z);
        scatter = mad(product3(light, transmission), max(0.05f, saturate(mad(distanceAlongRay,
            fade.x, fade.y))), scatter);
        totalWeight += weight;
        weightedDepth = mad(weight, distanceAlongRay, weightedDepth);
        filteredDepth = distanceAlongRay;
        transmission = 0;
    }

    bool useMaterial = crossedMaterial | !hasMaterial;
    materialTransmission = useMaterial ? saturate(product3(scale, materialTransmission - cutoff)) : transmission;
    materialTransmission = product3(max(0.05f, saturate(mad(materialDepth, fade.x, fade.y))), materialTransmission);
    if (asfloat(shell.w) + asfloat(shell.w) > surface.y)
        transmission = product3(max(0.05f, saturate(mad(surface.y, fade.x, fade.y))), transmission);

    // Reproject at the weighted depth, using the pre-background weights for motion.
    if (totalWeight > 0)
        weightedDepth = product(weightedDepth, 1 / totalWeight);
    LARP_PRECISE float fallback = filteredDepth > nearDepth ? min(filteredDepth, surface.y) : surface.y;
    LARP_PRECISE float depth = (totalWeight > 0) | (totalWeight < 0) ? weightedDepth : fallback;
    LARP_PRECISE float3 world = mad(depth, directionWS, negativeOrigin);
    LARP_PRECISE float3 velocity = motionWeight > 0 ? product3(weightedMotion, 1 / motionWeight) : 0;
    LARP_PRECISE float3 pos = asfloat(eyePosition.xyz) + (world + velocity);
    LARP_PRECISE float3 prevX = asfloat(origin.Load4(originBase + 416).xyw);
    LARP_PRECISE float3 prevY = asfloat(origin.Load4(originBase + 432).xyw);
    LARP_PRECISE float3 prevZ = asfloat(origin.Load4(originBase + 448).xyw);
    LARP_PRECISE float3 prevW = asfloat(origin.Load4(originBase + 464).xyw);
    LARP_PRECISE float3 projected = prevW + mad(prevZ, pos.z, mad(prevY, pos.y, product3(prevX, pos.x)));
    LARP_PRECISE float2 ndc = float2(product(projected.x, 1 / projected.z), product(projected.y, 1 / projected.z));
    LARP_PRECISE float2 delta = mad(float2(0.5f, -0.5f), ndc, 0.5f - float2(uvX, uvY));

    LARP_PRECISE float multiplier = asfloat(exposure.Load(exposureBase + 4));
    LARP_PRECISE float3 color = product3(multiplier, scatter);
    LARP_PRECISE float luma = mad(0.0721f, color.z, mad(0.2125f, color.x, product(0.7154f, color.y)));
#ifdef LARP_FAST_REPLACE
    // Resolve pixel outputs only after the nested marches release their temporaries.
    RWTexture2D<float4> materialThroughput = ResourceDescriptorHeap[slot(pass(288))];
    RWTexture2D<float4> fullThroughput = ResourceDescriptorHeap[slot(pass(320))];
    RWTexture2D<float4> luminanceOut = ResourceDescriptorHeap[slot(pass(416))];
    RWTexture2D<float4> materialColor = ResourceDescriptorHeap[slot(pass(448))];
    RWTexture2D<float4> motionOut = ResourceDescriptorHeap[slot(pass(480))];
    RWTexture2D<float4> fullColor = ResourceDescriptorHeap[slot(pass(512))];
    RWTexture2D<float4> clearOut = ResourceDescriptorHeap[slot(pass(544))];
    RWTexture2D<float4> densityOut = ResourceDescriptorHeap[slot(pass(576))];
#endif
    fullColor[pixel] = float4(color, 0);
#ifdef LARP_FAST_REPLACE
    materialColor[pixel] = float4(product3(multiplier, useMaterial ? materialScatter : scatter), 0);
#else
    precise float3 materialResult = product3(multiplier, useMaterial ? materialScatter : scatter);
    materialColor[pixel] = float4(materialResult, 0);
#endif
    fullThroughput[pixel] = float4(transmission, 0);
    materialThroughput[pixel] = float4(materialTransmission, 0);
#ifdef LARP_FAST_REPLACE
    motionOut[pixel] = float4(delta, weightedDepth, product(totalWeight, 1 / max(1, steps)));

    // Only the first channel belongs to this pass.
    densityOut[pixel] = float4(max(1e-6f, maxDensity), densityOut[pixel].yzw);
    LARP_PRECISE float4 history = luminanceOut[pixel];
    LARP_PRECISE float remaining = max(max(transmission.x, transmission.y), transmission.z);
    luminanceOut[pixel] = float4(mad(history.x, remaining, luma), history.yzw);
#else
    precise float inverseSteps = 1 / max(1, steps);
    precise float averageWeight = product(totalWeight, inverseSteps);
    motionOut[pixel] = float4(delta, weightedDepth, averageWeight);

    // Only the first channel belongs to this pass.
    densityOut[pixel] = float4(max(1e-6f, maxDensity), densityOut[pixel].yzw);
    precise float4 history = luminanceOut[pixel];
    precise float remaining = max(max(transmission.x, transmission.y), transmission.z);
    luminanceOut[pixel] = float4(mad(history.x, remaining, luma), history.yzw);
#endif
    clearOut[pixel] = 0;
}
