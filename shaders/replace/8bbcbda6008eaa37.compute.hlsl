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
precise float product(float a, float b) { return ((a == 0) | (b == 0)) ? 0 : a * b; }
// A NaN in either variable argument selects the lower candidate.
precise float median(float a, float b, float c)
{
    precise float lo = min(a, b);
    return isnan(a) | isnan(c) ? min(lo, c) : max(lo, min(max(a, b), c));
}

int sliceFor(float distanceAlongRay, float invRange, float2 config)
{
    precise float scaled = saturate(product(distanceAlongRay, invRange));
    precise float slice = product(product(68, config.x), log2(mad(scaled, config.y, 1)));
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

precise float3 product3(float3 a, float3 b)
{
    return float3(product(a.x, b.x), product(a.y, b.y), product(a.z, b.z));
}

precise float2 intersectSphere(float3 ray, float length2, float3 p, float radius)
{
    precise float b = mad(p.z, ray.z, mad(p.x, ray.x, product(p.y, ray.y))) * 2;
    precise float c = (p.z * p.z + (p.y * p.y + p.x * p.x)) - radius * radius;
    precise float disc = mad(b, b, -product(c, product(4, length2)));
    if ((length2 == 0) | (disc < 0)) return -1;
    precise float root = sqrt(disc);
    precise float inv = 1 / (length2 + length2);
    return float2(product(-b - root, inv), product(root - b, inv));
}

// Each of the four density channels has a 112-byte profile. The light
// march evaluates only two noise octaves and uses an extra scale.
precise float density(ByteAddressBuffer frame, uint base, uint channel, float height, float amount,
                      float3 a, float3 b, float previous, bool lighting)
{
    uint start = base + 2976 + channel * 112;
    precise float4 low = asfloat(frame.Load4(start));
    precise float4 high = asfloat(frame.Load4(start + 16));
    precise float4 ramp = asfloat(frame.Load4(start + 32));
    precise float4 first = asfloat(frame.Load4(start + 48));
    precise float4 second = asfloat(frame.Load4(start + 64));
    precise float4 response = asfloat(frame.Load4(base + 2384));
    precise float t = saturate(mad(height, ramp.w, ramp.z));
    precise float4 weight = mad(high - low, t, low);
    precise float3 noise = mad(second.xyz, b, product3(first.xyz, a));
    precise float bias = mad(second.w - first.w, amount, first.w);
    precise float strength = product(weight.w, saturate(product(ramp.x, amount)));
    precise float value;
    precise float delta;
    if (lighting)
    {
        precise float scale = asfloat(frame.Load(start + 96));
        value = max(0, product(strength, mad(noise.x, weight.x, mad(noise.y, weight.y, bias))));
        delta = mad(-value, scale, amount);
        value = product(scale, value);
    }
    else
    {
        precise float detail = mad(noise.z, weight.z, mad(noise.x, weight.x, product(noise.y, weight.y)));
        value = max(0, product(strength, bias + detail));
        delta = amount - value;
    }
    precise float edge = saturate(mad(abs(delta), response.y, response.x));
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

precise float extent(float3 p, bool useDepth)
{
    precise float r = max(abs(p.x), abs(p.y));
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
        precise float3 q = mad(c.scale[i], pointInLight, c.offset[i]);
        precise float r = extent(q, c.useDepth);
        if ((i == 3) | (((i != 0) | c.useFirst) & (c.limit > r)))
        {
            p.level = i;
            p.extent = r;
            p.coord = q;
        }
    }
    precise float row = (0.5f + float(p.level)) + p.coord.y;
    p.row = row;
    p.coord.xy = float2(0.5f + p.coord.x, product(0.25f, row));
    return p;
}

bool inside(Projection p)
{
    return !((p.coord.z < 0) | (p.coord.z > 1)) & (abs(p.extent) <= 0.5f);
}

precise float3 lightSpace(float3 q, float3 x, float3 y, float3 z)
{
    return mad(z, q.z, mad(y, q.y, product3(x, q.x)));
}

precise float3 shadowTint(Projection p, Texture2D<float4> depth, Texture2D<float4> tint)
{
    if (depth.SampleLevel(s6, p.coord.xy, 0).x < p.coord.z)
        return tint.SampleLevel(s0, p.coord.xy, 0).xyz;
    return 1;
}

precise float compareShadow(float3 p, Texture2D<float4> map)
{
    return map.SampleCmpLevelZero(s7, p.xy, p.z);
}

[numthreads(8, 4, 1)]
void main(uint3 group : SV_GroupID, uint3 lane : SV_GroupThreadID)
{
    ByteAddressBuffer frame = raw(scene(3232));
    uint frameBase = rowBase(scene(3232));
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
    RWTexture2D<float4> materialThroughput = ResourceDescriptorHeap[slot(pass(288))];
    RWTexture2D<float4> fullThroughput = ResourceDescriptorHeap[slot(pass(320))];
    RWTexture3D<float4> volumeThroughput = ResourceDescriptorHeap[slot(pass(352))];
    RWTexture3D<float4> volumeScatter = ResourceDescriptorHeap[slot(pass(384))];
    RWTexture2D<float4> luminanceOut = ResourceDescriptorHeap[slot(pass(416))];
    RWTexture2D<float4> materialColor = ResourceDescriptorHeap[slot(pass(448))];
    RWTexture2D<float4> motionOut = ResourceDescriptorHeap[slot(pass(480))];
    RWTexture2D<float4> fullColor = ResourceDescriptorHeap[slot(pass(512))];
    RWTexture2D<float4> clearOut = ResourceDescriptorHeap[slot(pass(544))];
    RWTexture2D<float4> densityOut = ResourceDescriptorHeap[slot(pass(576))];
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
    precise float4 surface = surfaceMap[pixel];
    uint quadrant = uint(surface.x);
    uint2 fullPixel = 2 * pixel + uint2((quadrant == 1) | (quadrant == 2), (quadrant == 2) | (quadrant == 3));
    precise float2 uv = asfloat(pixelScale.xy) * (float2(fullPixel) + 0.5f);
    precise float uvX = uv.x, uvY = uv.y;
    uint2 samplePixel = uint2(asfloat(dimensions) * uv);
    uint4 depthMask = depthBits[min(maskSize - 1, uint2(samplePixel.x, samplePixel.y >> 4))];
    precise float ndcX = mad(uvX, 2, -1);
    precise float ndcY = mad(uvY, -2, 1);

    // Every tie passes the original depth test. Do not elect one lane.
    precise float maxDepth = 0;
    [unroll] for (uint y = 0; y < 3; ++y)
        [unroll] for (uint x = 0; x < 3; ++x)
            maxDepth = max(maxDepth, surfaceMap[3 * cell + uint2(x, y)].y);
    bool writeVolume = surface.y == maxDepth;
    precise float rayX = mad(asfloat(rayRowX.x), ndcX, mad(ndcY, asfloat(rayRowX.y), asfloat(rayRowX.z)));
    precise float rayY = mad(asfloat(rayRowY.x), ndcX, mad(ndcY, asfloat(rayRowY.y), asfloat(rayRowY.z)));
    precise float rayZ = mad(asfloat(rayRowZ.x), ndcX, mad(ndcY, asfloat(rayRowZ.y), asfloat(rayRowZ.z)));
    precise float nearDepth = 0;
    if ((depthMask.x & (1u << (samplePixel.y & 15))) != 0)
    {
        precise float4 depths = depthMap.GatherRed(s0, float2(uvX, uvY));
        precise float nearest = min(min(min(depths.x, depths.y), depths.z), depths.w);
        if (nearest > 0)
        {
            uint2 depthParams = camera.Load2(cameraBase + 8u);
            precise float linearDepth = product(asfloat(depthParams.x),
                (1.0f / ((asfloat(depthParams.y) + 1.0f) - nearest)));
            nearDepth = max(0.0f, linearDepth);
        }
    }

    uint4 eyePosition = origin.Load4(originBase + 192);
    uint4 sliceParams = volume.Load4(volumeBase + 592);
    uint4 layerBounds = frame.Load4(frameBase + 992);
    uint4 shell = frame.Load4(frameBase + 2320);
    uint4 planet = sky.Load4(skyBase + 32);
    precise float3 negativeOrigin = 0.0f - asfloat(eyePosition.xyz);
    precise float eyeX = negativeOrigin.x, eyeY = negativeOrigin.y, eyeZ = negativeOrigin.z;
    precise float3 directionWS = float3(rayX, rayY, rayZ);
    precise float rayLength2 = mad(rayZ, rayZ, mad(rayX, rayX, rayY * rayY));
    precise float3 sphere = float3(-asfloat(eyePosition.xy) - asfloat(sliceParams.zw),
        asfloat(shell.z) + -asfloat(eyePosition.z));
    precise float2 boundsWS = intersectSphere(directionWS, rayLength2, sphere, asfloat(layerBounds.y) + asfloat(shell.z));
    precise float3 skyCenter = product3(0.001f, negativeOrigin) - asfloat(planet.yzw);
    skyCenter.z = asfloat(planet.x) + skyCenter.z;
    precise float2 boundsSky = 1000 * intersectSphere(directionWS, rayLength2, skyCenter, asfloat(planet.x));
    precise float depthLimit = 0;
    if (all(boundsSky > 0) & (asfloat(camera.Load(cameraBase + 56)) < surface.y))
        depthLimit = min(min(surface.y, boundsSky.x), boundsSky.y);
    else if (any(boundsWS > 0))
        depthLimit = min(surface.y, max(boundsWS.x, boundsWS.y));
    uint4 viewport = screen.Load4(screenBase + 0u);
    uint4 marchParams = frame.Load4(frameBase + 2048u);
    precise float farDepth = min(asfloat(marchParams.z), depthLimit);
    precise float4 blueNoise = jitterMap[uint3(fullPixel & 63, 0)];
    uint patternIndex = uint(int(asfloat(frame.Load(frameBase + 1200)))) & 0x3fffffffu;
    precise float4 densityLimit = densityDepth[uint2(uint(product(asfloat(viewport.z),
        uvX)), uint(product(asfloat(viewport.w), uvY)))];
    uint materialEnabled = ((octaveScale.w >> 9u) & 1u);
    precise float phaseOffset = product(0.25f, float(int(pattern(min(patternIndex, 69u)))));
    precise float jitterFrac = frac((phaseOffset + blueNoise.x));
    precise float jitter = ((jitterFrac >= 1.0f) ? 0.99999994f : jitterFrac);
    precise float materialDepth;
    bool hasMaterial = false;
    if (materialEnabled != 0)
    {
        precise float4 material = materialMap[pixel];
        materialDepth = material.x;
        hasMaterial = asuint(material.x) != 0xffffffffu;
    }
    else
    {
        materialDepth = asfloat(0xffffffffu);
    }
    uint4 limits = frame.Load4(frameBase + 1040u);
    precise float cutoff = asfloat(limits.z);
    precise float3 scatter = 0, transmission = 1;
    precise float3 materialScatter = 0, materialTransmission = 1;
    precise float3 weightedMotion = 0;
    precise float totalWeight = 0, weightedDepth = 0, filteredDepth = nearDepth;
    precise float previousSliceDepth = 0, distanceAlongRay = nearDepth;
    precise float maxDensity = 0, steps = 0, boundary = 0;
    bool crossedMaterial = false;
    if ((cutoff < 1) & (nearDepth <= farDepth))
    {
        // Phase functions depend only on the ray. Preserve the order of the
        // polynomial and the explicit fused multiply-adds.
        precise float invLength = rsqrt(rayLength2);
        precise float unitY = product(invLength, rayY);
        precise float unitX = product(invLength, rayX);
        precise float unitZ = product(invLength, rayZ);
        uint4 phaseGain = frame.Load4(frameBase + 1136u);
        uint4 sunAxis = frame.Load4(frameBase + 1168u);
        uint4 turbulence = frame.Load4(frameBase + 2016u);
        uint4 stepParams = frame.Load4(frameBase + 2448u);
        uint4 shadowParams = frame.Load4(frameBase + 2560u);
        uint4 cloudParams = frame.Load4(frameBase + 2848u);
        precise float anisotropy2 = (asfloat(shadowParams.x) * asfloat(shadowParams.x));
        precise float cosXY = mad(asfloat(sunAxis.x), unitX, product(asfloat(sunAxis.y), unitY));
        precise float mie2 = (asfloat(sky.Load4(skyBase + 96u).w) * asfloat(sky.Load4(skyBase + 96u).w));
        precise float sunCos = min(max(mad(asfloat(sunAxis.z), unitZ, cosXY), -1.0f), 1.0f);
        precise float logForward = product(-0.1429086f, (1.0f / (-1.67154f + asfloat(turbulence.w))));
        precise float absCos = abs(sunCos);
        bool facingSun = (0.0f < sunCos);
        precise float forwardG = exp2(logForward);
        precise float widthTerm = product(11.964097f, (1.0f / (5.52825f + asfloat(turbulence.w))));
        precise float mieGain = product(product(0.119366206f, (1.0f - mie2)), (1.0f / (2.0f + mie2)));
        precise float cosFactor = mad(sunCos, sunCos, 1.0f);
        precise float angleRoot = sqrt((1.0f - absCos));
        precise float acosPoly = mad(absCos, mad(absCos, mad(absCos, -0.0187293f, 0.074261f), -0.2121144f), 1.5707288f);
        precise float forwardG2 = (forwardG * forwardG);
        precise float acute = (angleRoot * acosPoly);
        precise float obtuse = mad(-angleRoot, acosPoly, 3.1415927f);
        precise float phaseWidth = exp2((5.229611f - widthTerm));
        precise float phaseMix = product(0.8642969f, (1.0f / (-0.641583f + asfloat(turbulence.w))));
        precise float phaseV = saturate(product(2.864789f, acute));
        precise float4 phaseSample = phaseMap.SampleLevel(s0, float2((facingSun ? 0.4375f : 0.5625f), phaseV), 0.0f);
        precise float logBackward = product(3.1837249f, (1.0f / (3.91029f + asfloat(turbulence.w))));
        precise float rayleigh = product(0.059683103f, cosFactor);
        precise float backwardG = exp2((-0.61882097f - logBackward));
        precise float minusTwiceCos = -((sunCos + sunCos));
        precise float mieBase = mad(asfloat(sky.Load4(skyBase + 96u).w), minusTwiceCos, (1.0f + mie2));
        precise float backwardG2 = (backwardG * backwardG);
        precise float shadowLog = product(1.5f, log2(mad(asfloat(shadowParams.x), minusTwiceCos, (1.0f + anisotropy2))));
        precise float normalization = (1.0f + product((1.0f + (backwardG2 + backwardG2)), (0.33333334f * phaseWidth)));
        precise float backwardWeight = (1.0f / exp2(product(1.5f, log2(mad(minusTwiceCos,
            backwardG, (1.0f + backwardG2))))));
        precise float forwardWeight = (1.0f / exp2(product(1.5f, log2(mad(minusTwiceCos,
            forwardG, (1.0f + forwardG2))))));
        precise float forwardPhase = product(product(0.07957747f, (1.0f - forwardG2)), forwardWeight);
        precise float backwardPhase = product(product(product(0.07957747f,
            (1.0f - backwardG2)), backwardWeight), mad((sunCos * sunCos), phaseWidth, 1.0f));
        precise float shadowPhase = product(0.07957747f, product((1.0f - anisotropy2), (1.0f / exp2(shadowLog))));
        precise float lookupV = product(1.9098593f, (-0.5235988f + ((-0.0f < sunCos) ? obtuse : acute)));
        precise float mie = product(product(mieGain, cosFactor), (1.0f / exp2(product(1.5f, log2(mieBase)))));
        precise float cloudPhase = mad(exp2((-0.96067333f - phaseMix)), mad(backwardPhase,
            (1.0f / normalization), -forwardPhase), forwardPhase);

        uint stepBudget = shell.y;
        precise float stepLimit = 0.1f;
        [loop] for (uint iteration = 0; ; ++iteration)
        {
            precise float stepLength = min(stepLimit, max(0.01f, (farDepth - distanceAlongRay)));
            precise float sampleDistance = mad(stepLength, jitter, distanceAlongRay);
            precise float sampleDepth = min(sampleDistance, farDepth);
            precise float sampleY = mad(sampleDepth, rayY, eyeY);
            precise float sampleX = mad(sampleDepth, rayX, eyeX);
            precise float sampleZ = mad(sampleDepth, rayZ, eyeZ);
            precise float radialY = (sampleY - asfloat(sliceParams.w));
            precise float radialX = (sampleX - asfloat(sliceParams.z));
            precise float radialZ = (asfloat(shell.z) + sampleZ);
            precise float kmY = product(0.001f, sampleY);
            precise float kmX = product(0.001f, sampleX);
            precise float kmZ = mad(0.001f, sampleZ, asfloat(planet.x));
            precise float shellDistance = sqrt(mad(radialZ, radialZ, mad(radialX, radialX, (radialY * radialY))));
            precise float planetDistance = sqrt(mad(kmZ, kmZ, mad(kmX, kmX, (kmY * kmY))));
            precise float relativeHeight = product(((shellDistance - asfloat(shell.z)) - asfloat(layerBounds.x)),
                asfloat(layerBounds.z));
            precise float height = saturate(relativeHeight);
            precise float skyZ;
            precise float skyX;
            precise float skyY;
            if ((0.05f + asfloat(planet.x)) >= planetDistance)
            {
                precise float altitude = (planetDistance - asfloat(planet.x));
                precise float invRadius = (1.0f / planetDistance);
                precise float upperHeight = (asfloat(sky.Load4(skyBase + 80u).x) - asfloat(planet.x));
                precise float clampedHeight = median(altitude, 0.05f, upperHeight);
                precise float clampedRadius = (asfloat(planet.x) + clampedHeight);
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
            precise float lookupDepth = sqrt(product(asfloat(marchParams.w), sampleDepth));
            precise float sunXY = mad(asfloat(sunAxis.x), skyX, product(asfloat(sunAxis.y), skyY));
            precise float4 rayleighSample = rayleighMap.SampleLevel(s1, float3(uvX, uvY, lookupDepth), 0.0f);
            precise float4 mieSample = mieMap.SampleLevel(s1, float3(uvX, uvY, lookupDepth), 0.0f);
            precise float sunDot = mad(asfloat(sunAxis.z), skyZ, sunXY);
            precise float4 airDensity = airMap.SampleLevel(s1, float3(uvX, uvY, lookupDepth), 0.0f);
            precise float4 airExtinction = extinctionMap.SampleLevel(s1, float3(uvX, uvY, lookupDepth), 0.0f);
            precise float4 multipleScatter = scatterMap.SampleLevel(s1, float3(uvX, uvY, lookupDepth), 0.0f);
            precise float projection = -sunDot;
            precise float tangentY = mad(projection, asfloat(sunAxis.y), skyY);
            precise float tangentX = mad(projection, asfloat(sunAxis.x), skyX);
            precise float tangentZ = mad(projection, asfloat(sunAxis.z), skyZ);
            uint4 curve = sky.Load4(skyBase + 176u);
            uint4 airRange = sky.Load4(skyBase + 192u);
            uint4 airScale = sky.Load4(skyBase + 224u);
            precise float tangentLength = sqrt(mad(tangentZ, tangentZ, mad(tangentX, tangentX, (tangentY * tangentY))));
            precise float horizon = max(((0.0f < sunDot) ? 1.0f : 0.0f),
                saturate(((1.0f - asfloat(planet.x)) + tangentLength)));
            precise float normalizedDepth = saturate(product(asfloat(airScale.x), sampleDepth));
            precise float curveOffset = product(asfloat(curve.w), (asfloat(curve.z) - normalizedDepth));
            precise float curveValue;
            if (asfloat(curve.z) > normalizedDepth)
                curveValue = product(product(asfloat(curve.z), normalizedDepth), 1 / (curveOffset + normalizedDepth));
            else
                curveValue = mad(product(1 - asfloat(curve.z), normalizedDepth - 1),
                    1 / ((1.000001f - normalizedDepth) - curveOffset), 1);
            precise float skyR = mad((product(mieSample.x, mie) + product(rayleighSample.x,
                rayleigh)), horizon, multipleScatter.x);
            precise float skyG = mad((product(mieSample.y, mie) + product(rayleighSample.y,
                rayleigh)), horizon, multipleScatter.y);
            precise float skyB = mad((product(mieSample.z, mie) + product(rayleighSample.z,
                rayleigh)), horizon, multipleScatter.z);
            precise float curveGain = mad((asfloat(curve.y) - 1.0f), saturate(curveValue), 1.0f);
            uint4 skyGain = frame.Load4(frameBase + 2592u);
            uint4 phaseParams = frame.Load4(frameBase + 1152u);
            precise float radialGain = mad((asfloat(airRange.y) - asfloat(airRange.x)),
                saturate(mad(shellDistance, asfloat(airScale.y), asfloat(airScale.z))), asfloat(airRange.x));
            precise float airGain = product(product(0.0001f, curveGain), radialGain);

            // Accumulate the three media in order. Density, extinction and
            // the weight for the motion vector have different scales.
            precise float3 air = product3(airGain, airDensity.xyz);
            precise float3 extinctionRGB = product3(airGain, airExtinction.xyz);
            precise float airWeight = max(max(air.x, air.y), air.z);
            precise float3 cloud = 0, phase = 0, flow = 0;
            precise float flowWeight = 0, cloudAmount = 0, combinedWeight = airWeight;
            if ((height > 0) & (height < asfloat(cloudParams.x)))
            {
                precise float cloudU = mad(asfloat(frame.Load4(frameBase + 1008u).x), sampleX, 0.5f);
                precise float cloudV = mad(asfloat(frame.Load4(frameBase + 1008u).x), sampleY, 0.5f);
                precise float4 layers = cloudMap.SampleLevel(s2, float3(cloudU, cloudV, height), 0.0f);
                precise float peakDensity = 0;
                if (any(layers > 0))
                {
                    precise float relativeY = (asfloat(eyePosition.y) + sampleY);
                    precise float relativeX = (asfloat(eyePosition.x) + sampleX);
                    precise float relativeZ = (asfloat(eyePosition.z) + sampleZ);
                    uint4 warpParams = frame.Load4(frameBase + 2624u);
                    precise float sampleRange = sqrt(mad(relativeZ, relativeZ,
                        mad(relativeX, relativeX, (relativeY * relativeY))));
                    precise float ramp = saturate(product(32.0f, height));
                    precise float layer0 = product(ramp, layers.x);
                    precise float layer1 = product(ramp, layers.y);
                    precise float layer2 = product(ramp, layers.z);
                    precise float layer3 = product(ramp, layers.w);
                    precise float warpFade = saturate(mad(sampleRange, asfloat(warpParams.x), asfloat(warpParams.y)));
                    bool useWarp = (0.0f < warpFade);
                    precise float2 warpXY = 0;
                    if (useWarp)
                    {
                        precise float3 coord = mad(asfloat(warpParams.z), float3(sampleX, sampleY, sampleZ),
                                                   asfloat(turbulence.xyz));
                        precise float4 warpSample = noiseMap.SampleLevel(s3, coord, 0);
                        uint4 warpWeights = frame.Load4(frameBase + 2608u);
                        precise float warp01 = mad(asfloat(warpWeights.x), layer0,
                            product(asfloat(warpWeights.y), layer1));
                        precise float weightedWarp = mad(asfloat(warpWeights.z),
                            layer2, mad(asfloat(warpWeights.w), layer3, warp01));
                        precise float warpStrength = product(weightedWarp,
                            (1.0f / ((layer0 + layer1) + (layer2 + layer3))));
                        precise float warp = product(warpStrength, warpFade);
                        warpXY = float2(product(warpSample.x - 0.5f, warp), product(warpSample.y - 0.5f, warp));
                    }
                    precise float3 noisePoint = warpXY.xyx + float3(sampleX, sampleY, sampleZ);
                    precise float3 octave0 = asfloat(frame.Load3(frameBase + 1968));
                    precise float3 octave1 = asfloat(frame.Load3(frameBase + 1984));
                    precise float2 noise1 = noiseMap.SampleLevel(s4, mad(asfloat(octaveScale.y),
                        noisePoint, octave1), 0).xy;
                    precise float2 noise0 = noiseMap.SampleLevel(s4, mad(asfloat(octaveScale.x),
                        noisePoint, octave0), 0).xy;
                    precise float2 detail = 0.5f;
                    if (sampleRange < abs(asfloat(marchParams.y)))
                    {
                        precise float3 octave2 = asfloat(frame.Load3(frameBase + 2000));
                        detail = noiseMap.SampleLevel(s4, mad(asfloat(octaveScale.z), noisePoint, octave2), 0).xy;
                    }
                    precise float3 noiseA = mad(float3(noise0.x, noise1.x, detail.x), 2, -1);
                    precise float3 noiseB = mad(float3(noise0.y, noise1.y, detail.y), 2, -1);
                    peakDensity = density(frame, frameBase, 0, height, layer0, noiseA, noiseB, peakDensity, false);
                    peakDensity = density(frame, frameBase, 1, height, layer1, noiseA, noiseB, peakDensity, false);
                    peakDensity = density(frame, frameBase, 2, height, layer2, noiseA, noiseB, peakDensity, false);
                    peakDensity = density(frame, frameBase, 3, height, layer3, noiseA, noiseB, peakDensity, false);
                }
                cloudAmount = saturate(peakDensity);
                cloud = product3(asfloat(frame.Load3(frameBase + 848)), cloudAmount);
                precise float weight = max(max(cloud.x, cloud.y), cloud.z);
                precise float3 coefficient = asfloat(frame.Load3(frameBase + 944));
                precise float3 velocityScale = product3(coefficient, weight);
                flowWeight = sqrt(mad(velocityScale.z, velocityScale.z,
                    mad(velocityScale.x, velocityScale.x, velocityScale.y * velocityScale.y)));
                extinctionRGB = mad(coefficient, cloudAmount, extinctionRGB);
                flow = product3(flowWeight, -asfloat(frame.Load3(frameBase + 1952)));
                combinedWeight = weight + airWeight;
                phase = product3(asfloat(frame.Load3(frameBase + 656)), weight);
            }

            // March toward the light while the cloud sample is live. This keeps
            // the later terrain and shadow terms out of the inner loop.
            precise float3 lightTransmission = 1;
            if (cloudAmount > 0)
            {
                precise float tapLimit = product(8.0f, saturate((product(0.0002f, -sampleDistance) + 1.0f)));
                precise float tapCount = product(tapLimit, sqrt(max(max(transmission.x,
                    transmission.y), transmission.z)));
                int lightSamples = int(max(4.0f, tapCount));
                precise float previousStep = 0;
                precise float3 sunStep = asfloat(frame.Load3(frameBase + 1184));
                [loop] for (int i = 0; i < lightSamples; ++i)
                {
                    if (i == 4096) return;
                    precise float t = product(0.5f + float(i), 1 / float(lightSamples));
                    precise float distanceToLight = product(500, t * t);
                    precise float3 pointOnRay = mad(sunStep, distanceToLight, float3(sampleX, sampleY, sampleZ));
                    precise float3 relative = float3(pointOnRay.xy - asfloat(sliceParams.zw),
                        asfloat(shell.z) + pointOnRay.z);
                    precise float radius = sqrt(mad(relative.z, relative.z,
                        mad(relative.x, relative.x, relative.y * relative.y)));
                    precise float h = saturate(product((radius - asfloat(shell.z)) - asfloat(layerBounds.x),
                        asfloat(layerBounds.z)));
                    precise float3 extinction = 0;
                    if ((h > 0) & (h < 1))
                    {
                        precise float2 st = mad(asfloat(frame.Load(frameBase + 1008)), pointOnRay.xy, 0.5f);
                        precise float4 amount = cloudMap.SampleLevel(s2, float3(st, h), 0);
                        precise float d = 0;
                        if (any(amount > 0))
                        {
                            precise float3 offsetA = asfloat(frame.Load3(frameBase + 1968));
                            precise float3 offsetB = asfloat(frame.Load3(frameBase + 1984));
                            precise float2 a = noiseMap.SampleLevel(s4,
                                mad(asfloat(octaveScale.x), pointOnRay, offsetA), 2).xy;
                            precise float2 b = noiseMap.SampleLevel(s4,
                                mad(asfloat(octaveScale.y), pointOnRay, offsetB), 2).xy;
                            precise float3 noiseA = float3(mad(float2(a.x, b.x), 2, -1), 0);
                            precise float3 noiseB = float3(mad(float2(a.y, b.y), 2, -1), 0);
                            precise float ramp = saturate(product(32, h));
                            [unroll] for (uint j = 0; j < 4; ++j)
                                d = density(frame, frameBase, j, h, product(ramp, amount[j]), noiseA, noiseB, d, true);
                        }
                        extinction = product3(asfloat(frame.Load3(frameBase + 944)), saturate(d));
                    }
                    precise float step = product(-1.442695f, distanceToLight - previousStep);
                    lightTransmission = product3(exp2(product3(step, extinction)), lightTransmission);
                    if (any(lightTransmission == 0)) break;
                    previousStep = distanceToLight;
                }
            }

            precise float3 ground = 0;
            precise float groundWeight = 0, noiseWidth = 0, noiseLevel = 0, visibility = 1;
            if (asfloat(view.Load(viewBase + 1756u)) > sampleZ)
            {
                uint4 distortion = frame.Load4(frameBase + 2624u);
                precise float distortionFade = saturate(mad(sampleDepth, asfloat(distortion.x), asfloat(distortion.y)));
                precise float amplitude = product(asfloat(frame.Load4(frameBase + 1968u).w), distortionFade);
                precise float shiftX;
                precise float shiftY;
                if (amplitude > 0)
                {
                    uint4 noiseOffset = frame.Load4(frameBase + 2032u);
                    precise float noiseU = mad(asfloat(frame.Load4(frameBase + 2640u).z),
                        sampleX, asfloat(noiseOffset.x));
                    precise float noiseV = mad(asfloat(frame.Load4(frameBase + 2640u).z),
                        sampleY, asfloat(noiseOffset.y));
                    precise float noiseW = mad(asfloat(frame.Load4(frameBase + 2640u).z),
                        sampleZ, asfloat(noiseOffset.z));
                    precise float4 displacement = noiseMap.SampleLevel(s3, float3(noiseU, noiseV, noiseW), 0.0f);
                    shiftX = product((-0.5f + displacement.x), amplitude);
                    shiftY = product((-0.5f + displacement.y), amplitude);
                }
                else
                {
                    shiftX = 0.0f;
                    shiftY = 0.0f;
                }
                precise float shiftedZ = (shiftX + sampleZ);
                uint4 groundScale = frame.Load4(frameBase + 528u);
                uint4 groundOffset = frame.Load4(frameBase + 544u);
                precise float groundU = mad(asfloat(groundScale.x), (shiftX + sampleX), asfloat(groundOffset.x));
                precise float groundV = mad((shiftY + sampleY), -(asfloat(groundScale.y)),
                    (1.0f - asfloat(groundOffset.y)));
                precise float invFalloff = (1.0f / (1e-07f + asfloat(frame.Load4(frameBase + 2672u).w)));
                precise float4 terrain = terrainMap.SampleLevel(s5, float2(groundU, groundV), 0.0f);
                bool below = (sampleZ < (terrain.y - asfloat(frame.Load4(frameBase + 2864u).x)));
                visibility = below ? 0 : 1;
                if (asfloat(camera.Load(cameraBase + 56)) < distanceAlongRay)
                    boundary = (shiftedZ < terrain.y) & (terrain.y > 0) ? 1 : 0;
                precise float amount = product(saturate(product(terrain.x - shiftedZ, invFalloff)), terrain.z);
                if (amount > 0)
                {
                    ground = product3(asfloat(frame.Load3(frameBase + 816)), amount);
                    groundWeight = max(max(ground.x, ground.y), ground.z);
                    extinctionRGB = mad(asfloat(frame.Load3(frameBase + 912)), amount, extinctionRGB);
                    precise float2 noise = asfloat(frame.Load2(frameBase + 720));
                    noiseWidth = product(noise.y, groundWeight);
                    noiseLevel = product(noise.x, groundWeight);
                    phase = mad(asfloat(frame.Load3(frameBase + 624)), groundWeight, phase);
                }
            }

            precise float mediumWeight = groundWeight + combinedWeight;
            precise float phaseWeight = mad(asfloat(phaseParams.y), groundWeight,
                product(asfloat(phaseParams.x), airWeight));
            uint4 noiseParams = frame.Load4(frameBase + 496u);
            uint4 noiseStep = frame.Load4(frameBase + 512u);
            precise float driftWeight = product(asfloat(noiseStep.w), groundWeight);
            bool hasMedium = (0.0f < mediumWeight);
            precise float inverseWeight = (hasMedium ? (1.0f / mediumWeight) : groundWeight);
            precise float unitWeight = (hasMedium ? product(inverseWeight, mediumWeight) : 1.0f);
            precise float drift = (hasMedium ? product(inverseWeight, driftWeight) : driftWeight);
            precise float threshold = (hasMedium ? product(inverseWeight, noiseLevel) : noiseLevel);
            precise float transitionWidth = (hasMedium ? product(inverseWeight, noiseWidth) : noiseWidth);
            precise float phaseAmplitude = (hasMedium ? product(inverseWeight, phase.x) : phase.x);
            precise float phaseU = (hasMedium ? product(inverseWeight, phase.y) : phase.y);
            precise float phaseTint = (hasMedium ? product(inverseWeight, phase.z) : phase.z);
            precise float noiseFade = saturate(mad(asfloat(noiseParams.x), distanceAlongRay, asfloat(noiseParams.y)));

            // Two offset noise taps modulate both the ground term and extinction.
            if ((noiseFade < 1) & ((transitionWidth > 0) | (transitionWidth < 0)) & ((threshold > 0) | (threshold < 0)))
            {
                uint4 frequency = frame.Load4(frameBase + 480u);
                precise float3 coord = product3(asfloat(frequency.zzw), float3(sampleX, sampleY, sampleZ));
                precise float3 motion = product3(asfloat(noiseStep.xyz), drift);
                uint sequence = noiseParams.z * 3;
                precise float time = asfloat(noiseParams.w);
                precise float3 first = mad(patternOffset(sequence + 4), drift, mad(coord, 4, -product3(time, motion)));
                precise float3 second = mad(patternOffset(sequence + 7), drift,
                    mad(coord, 4, -product3(time - 1, motion)));
                precise float4 firstNoise = groundNoise.SampleLevel(s4, first, 0);
                precise float4 secondNoise = groundNoise.SampleLevel(s4, second, 0);
                precise float difference = mad(asfloat(noiseParams.w),
                    (secondNoise.x - firstNoise.x), (firstNoise.x - threshold));
                precise float fraction = saturate(product(difference, (1.0f / transitionWidth)));
                precise float fraction2 = (fraction * fraction);
                precise float cubic = ((-2.0f * fraction) + 3.0f);
                precise float modulation = mad(mad(-fraction2, cubic, 1.0f), noiseFade, product(fraction2, cubic));
                extinctionRGB = product3(modulation, extinctionRGB);
                ground = product3(modulation, ground);
            }

            precise float worldX = (asfloat(eyePosition.x) + sampleX);
            precise float worldY = (asfloat(eyePosition.y) + sampleY);
            precise float worldZ = (asfloat(eyePosition.z) + sampleZ);
            uint4 mapX = shadow.Load4(shadowBase + 528u);
            uint4 mapY = shadow.Load4(shadowBase + 544u);
            uint4 mapZ = shadow.Load4(shadowBase + 560u);
            precise float mapXY0 = mad(asfloat(mapX.y), worldY, product(asfloat(mapX.x), worldX));
            precise float mapXY1 = mad(asfloat(mapY.y), worldY, product(asfloat(mapY.x), worldX));
            precise float mapXY2 = mad(asfloat(mapZ.y), worldY, product(asfloat(mapZ.x), worldX));
            precise float mapU = (asfloat(mapX.w) + mad(asfloat(mapX.z), worldZ, mapXY0));
            precise float mapV = (asfloat(mapY.w) + mad(asfloat(mapY.z), worldZ, mapXY1));
            precise float centeredU = mad(mapU, 2.0f, -1.0f);
            precise float centeredV = mad(mapV, 2.0f, -1.0f);
            precise float edgeFade;
            precise float mapBias;
            precise float mapScale;
            precise float mapLimit;
            if (!((abs(centeredV) > 1) | (abs(centeredU) > 1)))
            {
                precise float4 mapSample = opticalMap.SampleLevel(s0, float2(mapU, mapV), 1.0f);
                precise float mapExtent = max(abs(centeredU), abs(centeredV));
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
            precise float opticalDepth = mad(mapScale, (asfloat(mapZ.w) + mad(asfloat(mapZ.z),
                worldZ, mapXY2)), -mapBias);
            uint4 shadowCurve = frame.Load4(frameBase + 1088u);
            uint4 shadowFade = frame.Load4(frameBase + 2960u);
            precise float shadowValue = (asfloat(shadowCurve.y) + exp2(product(-1.442695f,
                min(mapLimit, max(0.0f, opticalDepth)))));
            precise float fadeByDistance = saturate(mad(distanceAlongRay, asfloat(shadowFade.z), asfloat(shadowFade.w)));
            bool skipShadow = (shadow.Load4(shadowBase + 48u).w == 0u);
            precise float shadowClamp = saturate(shadowValue);
            precise float fadedWeight = product(fadeByDistance, unitWeight);
            precise float shadowMix = mad((asfloat(shadowCurve.z) - shadowClamp), edgeFade, shadowClamp);
            precise float3 sunVisibility = 1;
            precise float3 localVisibility = skipShadow ? fadedWeight : unitWeight;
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
                precise float3 axisX = asfloat(shadow.Load3(shadowBase));
                precise float3 axisY = asfloat(shadow.Load3(shadowBase + 16));
                precise float3 axisZ = asfloat(shadow.Load3(shadowBase + 32));
                precise float3 direction = -asfloat(sun.Load3(sunBase + 272));
                precise float cosine = mad(unitZ, direction.z, mad(unitX, direction.x, product(unitY, direction.y)));
                precise float angle = mad(mad(cosine * cosine, -0.698131f, -0.872664f), cosine, 1.5707964f);
                precise float weight = saturate(product(0.31830987f, -angle) + 1);
                precise float countRange = asfloat(cloudParams.y) - 2;
                precise float fade = saturate(product(0.071428575f, distanceAlongRay - 16));
                precise float count = max(1, round(mad(mad(-weight, countRange, -1), fade, mad(weight, countRange, 2))));
                Projection center = project(c, lightSpace(float3(worldX, worldY, worldZ), axisX, axisY, axisZ));
                sunVisibility = unitWeight;
                if (count > 1)
                {
                    precise float3 ray = float3(rayX, rayY, rayZ);
                    precise float3 eye = asfloat(eyePosition.xyz);
                    precise float3 negativeEye = float3(eyeX, eyeY, eyeZ);
                    precise float3 start = eye + mad(distanceAlongRay, ray, negativeEye);
                    precise float3 finish = eye + mad(stepLength + distanceAlongRay, ray, negativeEye);
                    precise float3 p = lightSpace(start, axisX, axisY, axisZ);
                    precise float3 delta = lightSpace(finish, axisX, axisY, axisZ) - p;
                    precise float invCount = 1 / count;
                    precise float endTap = (jitter - 1) + count;
                    precise float3 firstPoint = mad(product(jitter, invCount), delta, p);
                    Projection first = project(c, firstPoint);
                    if (inside(first))
                    {
                        Projection last = project(c, mad(product(endTap, invCount), delta, p));
                        precise float3 tint = shadowTint(center, shadowDepth, shadowColors);
                        precise float sum = compareShadow(first.coord, shadowMap);
                        precise float span = count - 1;
                        precise float3 projectedStep = last.coord - first.coord;
                        projectedStep.y = product(0.25f, last.row - first.row);
                        precise float3 stride = product3(delta, product(endTap - jitter, invCount));
                        // Interpolate after projection only for a single cascade.
                        [loop] for (uint tap = 1; float(tap) < span; ++tap)
                        {
                            if (tap > 4096) return;
                            precise float t = product(float(tap), 1 / span);
                            precise float3 q;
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
                    precise float2 bounds = shadowBounds.SampleLevel(s6, center.coord.xy, 0).xy;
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
            precise float ambientU = mad(asfloat(ambientParams.z), worldX, asfloat(ambientParams.x));
            precise float ambientV = mad(asfloat(ambientParams.z), worldY, asfloat(ambientParams.y));
            precise float4 upperSky = skyUpper.SampleLevel(s0, float3(ambientU, ambientV, 0.0f), 0.0f);
            precise float4 lowerSky = skyLower.SampleLevel(s0, float3(ambientU, ambientV, 0.0f), 0.0f);
            uint4 lightColor = light.Load4(lightBase + 144u);
            precise float4 lightProfile = altitudeMap.SampleLevel(s0, exp2(product(0.25f,
                log2(product(0.000125f, sampleZ)))), 0.0f);
            uint4 illumination = frame.Load4(frameBase + 1104u);
            precise float scaledZ = product(asfloat(frame.Load4(frameBase + 2144u).w), sampleZ);
            precise float heightBlend = saturate(scaledZ);
            // Interpolate the two sky layers before applying the view-volume fade.
            precise float intensity = asfloat(exposure.Load(exposureBase + 8));
            precise float3 lower = product3(intensity, product3(0.88622755f, lowerSky.xyz));
            precise float3 change = product3(intensity, product3(0.88622755f, upperSky.xyz - lowerSky.xyz));
            precise float3 ambient = mad(change, heightBlend, lower);
            precise float3 indirect = product3(ambient, unitWeight);
            precise float3 incident = product3(asfloat(illumination.xyz), lightProfile.xyz);
            precise float3 shadowFactor = mad(asfloat(shadowParams.w), localVisibility.yxz - fadedWeight, fadedWeight);
            precise float sliceDepth = product(asfloat(depthScale.x),
                log2(mad(asfloat(depthScale.y), sampleDistance, 1)));
            precise float indirectLength = sqrt(mad(indirect.z, indirect.z,
                mad(indirect.x, indirect.x, indirect.y * indirect.y)));
            if (sliceDepth < 1)
            {
                precise float z = max(0, sliceDepth - 1 / float(volume.Load(volumeBase + 1012)));
                precise float blend = saturate(product(19.999996f, sliceDepth - 0.95f));
                precise float3 sampleRGB = ambientMap.SampleLevel(s0, float3(uv, z), 0).xyz;
                precise float3 irradiance = max(0, product3(0.88622755f, sampleRGB));
                precise float gain = asfloat(exposure.Load(exposureBase));
                indirect = product3(mad(mad(-gain, irradiance, ambient), blend, product3(gain, irradiance)), unitWeight);
            }
            precise float3 background = product3(product(asfloat(frame.Load(frameBase + 2584)), visibility), indirect);
            precise float3 cloudLight = 0;
            if (cloudAmount > 0)
            {
                precise float2 st = mad(asfloat(frame.Load(frameBase + 1008)), float2(sampleX, sampleY), 0.5f);
                cloudLight = product3(intensity, cloudLighting.SampleLevel(s2, float3(st, height), 0).xyz);
            }

            uint4 groundParams = frame.Load4(frameBase + 2368u);
            precise float groundPeak = mad(asfloat(groundParams.z), max(max(ground.x, ground.y), ground.z), -1.0f);
            precise float g = product(saturate(product(groundPeak, -2.0f)),
                (hasMedium ? product(inverseWeight, phaseWeight) : phaseWeight));
            precise float logPhase = product(1.5f, log2(mad(minusTwiceCos, g, mad(g, g, 1.0f))));
            precise float groundPhase = product(0.07957747f, product(mad(-g, g, 1.0f), (1.0f / exp2(logPhase))));
            precise float3 phaseColor = 0;
            if (phaseAmplitude > 0)
                phaseColor = product3(phaseMap.SampleLevel(s0, float2(product(0.3125f,
                    phaseU), saturate(lookupV)), 0).xyz, phaseAmplitude);
            if (phaseTint > 0)
            {
                precise float3 tint = product3(product3(asfloat(facingSun ? phaseGain.x : phaseGain.y),
                    phaseSample.xyz), phaseTint);
                phaseColor = mad(tint, saturate(product(1.25f, height)), phaseColor);
            }
            precise float phaseBlend = saturate((shadowMix - 0.5f) * 2);
            precise float lobe = product(visibility, product(asfloat(shadowParams.y), shadowPhase));
            precise float3 direct = product3(asfloat(light.Load(lightBase + 240)),
                product3(product3(shadowFactor, shadowMix), incident));
            precise float3 bounce = product3(asfloat(lightColor.xyz), product3(product3(lobe,
                shadowFactor), indirectLength));
            precise float bounceScale = mad(0.5f, 1 - shadowMix, shadowMix);
            precise float3 cloudSource = 0;
            if (cloudAmount > 0)
            {
                precise float3 delta = lightTransmission - 0.01f;
                precise float3 through = saturate(product3(1.010101f, delta));
                precise float fog = (shadowClamp - 0.1f) + product(saturate(1 - shadowValue), edgeFade);
                precise float coverage = saturate(product(1.1111112f, fog));
                precise float peak = max(max(cloud.x, cloud.y), cloud.z);
                precise float3 fill = mad(0.5f, saturate(product3(-delta, 1.010101f) + 1), through);
                precise float3 slope = asfloat(frame.Load3(frameBase + 2080));
                precise float3 offset = asfloat(frame.Load3(frameBase + 2096));
                precise float3 response = saturate(mad(peak, slope, offset));
                precise float3 diffuse = mad(abs(asfloat(illumination.w)), mad(coverage, sunVisibility, -1), 1);
                precise float3 attenuation = mad(0.75f, mad(-diffuse, through, 1), product3(diffuse, through));
                precise float phaseTerm = mad(0.31830987f, response.y, product(response.x, cloudPhase));
                precise float3 beam = product3(product3(product3(asfloat(lightColor.w), incident), through),
                    phaseTerm + product3(phaseBlend, phaseColor));
                precise float3 lit = mad(beam, product3(coverage, sunVisibility), product3(fill, bounce));
                cloudSource = mad(product3(response.z, cloudLight), attenuation, lit);
            }

            uint4 localGain = frame.Load4(frameBase + 2176u);
            uint4 localUV = frame.Load4(frameBase + 2224u);
            uint4 localRange = frame.Load4(frameBase + 2240u);
            uint4 radial = frame.Load4(frameBase + 2256u);
            precise float lodDepth = product(sampleZ, (1.0f / asfloat(frame.Load4(frameBase + 2208u).z)));
            precise float2 texCoord = mad(asfloat(localUV.zw), float2(sampleX, sampleY), asfloat(localUV.xy));
            precise float mip = max(0, asfloat(groundParams.w) + (1 + log2(lodDepth)));
            precise float4 localSample = localMap.SampleLevel(s5, texCoord, mip);
            uint4 vertical = frame.Load4(frameBase + 2192u);
            uint4 localBias = frame.Load4(frameBase + 2880u);
            precise float worldDistance = sqrt(mad(worldZ, worldZ, mad(worldX, worldX, (worldY * worldY))));
            precise float verticalFade = saturate((1.0f - mad(asfloat(vertical.z), sampleZ, asfloat(vertical.y))));
            precise float localFade = mad((asfloat(localRange.w) - asfloat(localRange.z)),
                saturate(mad(worldDistance, asfloat(localRange.x), asfloat(localRange.y))), asfloat(localRange.z));
            precise float localScale = exp2(product(asfloat(vertical.w), log2(verticalFade)));
            precise float localR = product(localScale, mad(asfloat(localGain.x), localSample.x, asfloat(localBias.y)));
            precise float localG = product(localScale, mad(asfloat(localGain.y), localSample.y, asfloat(localBias.z)));
            precise float localB = product(localScale, mad(asfloat(localGain.z), localSample.z, asfloat(localBias.w)));
            precise float radialFade;
            if (asfloat(radial.z) != -1)
            {
                precise float dy = (sampleY - asfloat(radial.y));
                precise float dx = (sampleX - asfloat(radial.x));
                precise float radialDistance = mad(asfloat(radial.z), sqrt(mad(dx, dx, (dy * dy))), -(asfloat(radial.w)));
                precise float radialT = saturate(product(radialDistance, (1.0f / (1.0f - asfloat(radial.w)))));
                radialFade = mad((radialT * radialT), ((-2.0f * radialT) + 3.0f), 0.0001f);
            }
            else
            {
                radialFade = 1.0f;
            }
            precise float3 local = product3(product3(float3(localR, localG, localB), localFade), radialFade);
            precise float3 scaledSky = product3(product3(product3(asfloat(skyGain.xyz),
                float3(skyR, skyG, skyB)), airGain), shadowFactor);
            precise float skyBlend = saturate(product(1.3333334f, shadowMix - 0.25f));
            precise float occlusion = skipShadow ? unitWeight : 1;
            precise float3 localTerm = mad(occlusion, local, product3(direct, mad(phaseBlend, phaseColor, groundPhase)));
            precise float3 airTerm = mad(product3(local, visibility), occlusion,
                product3(asfloat(skyGain.w), background));
            precise float3 groundTerm = mad(localTerm, visibility, background + product3(bounce, bounceScale));
            precise float ceiling = asfloat(view.Load(viewBase + 1224));
            precise float3 skyTerm = product3(scaledSky, skyBlend);
            skyTerm = float3(median(skyTerm.x, 0, ceiling), median(skyTerm.y, 0, ceiling), median(skyTerm.z, 0, ceiling));
            precise float3 source = mad(groundTerm, ground, mad(airTerm, air, product3(cloudSource, cloud)));
            precise float3 lightingRGB = mad(product3(skyTerm, visibility), occlusion, source);
            precise float3 combined = (cloud + air) + ground;
            precise float samplePeak = max(max(combined.x, combined.y), combined.z);

            // Integrate the material crossing independently of the full step.
            precise float nextDistance = stepLength + distanceAlongRay;
            precise float3 invExtinction = 1 / max(1e-6f, extinctionRGB);
            if ((distanceAlongRay < materialDepth) & (materialDepth < nextDistance))
            {
                precise float span = product(-1.442695f, materialDepth - distanceAlongRay);
                precise float3 factor = exp2(product3(span, extinctionRGB));
                precise float3 added = product3(product3(1 - factor, lightingRGB), invExtinction);
                materialScatter = mad(added, transmission, scatter);
                materialTransmission = product3(factor, transmission);
                crossedMaterial = true;
            }

            precise float3 attenuation = exp2(product3(product(-1.442695f, stepLength), extinctionRGB));
            precise float3 increment = product3(product3(1 - attenuation, lightingRGB), invExtinction);
            scatter = mad(increment, transmission, scatter);
            transmission = product3(attenuation, transmission);
            precise float contribution = max(1e-12f, max(max(increment.x, increment.y), increment.z));
            weightedDepth = mad(contribution, distanceAlongRay, weightedDepth);
            totalWeight = contribution + totalWeight;
            precise float3 motion = flowWeight > 0 ? product3(flow, 1 / flowWeight) : 0;
            weightedMotion = mad(motion, contribution, weightedMotion);
            precise float squared = transmission.x * transmission.x;
            filteredDepth = mad(squared * squared, distanceAlongRay - filteredDepth, filteredDepth);

            // The first span starts at zero even if nearDepth was clipped.
            if (writeVolume)
            {
                precise float invRange = 1 / asfloat(volume.Load(volumeBase + 576));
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
            precise float stepFraction = saturate(product(nextDistance, 1 / asfloat(limits.w)));
            uint nextBudget;
            precise float nextStep;
            if (1.0f > stepFraction)
            {
                uint4 gridParams = frame.Load4(frameBase + 2464u);
                uint4 gridSize = frame.Load4(frameBase + 2480u);
                precise float rows = float(gridSize.y);
                precise float columns = float(gridSize.x);
                precise float slices = float(gridSize.z);
                precise float gridDepth = product(asfloat(gridParams.w),
                    log2(mad(asfloat(gridParams.z), nextDistance, 1.0f)));
                precise float4 stepMask = stepMap.SampleLevel(s0, float3(uvX, uvY, gridDepth), 0.0f);
                uint gridY = uint(int(min((-1.0f + rows), floor(product(rows, uvY)))));
                uint gridX = uint(int(min((-1.0f + columns), floor(product(columns, uvX)))));
                precise float stepRange = mad(mad(stepFraction, (asfloat(stepParams.y) - 1.0f),
                    1.0f), asfloat(stepParams.x), -0.1f);
                uint gridZ = uint(int(min((-1.0f + slices), floor(product(slices, gridDepth)))));
                precise float opacity = (1.0f - max(max(transmission.x, transmission.y), transmission.z));
                precise float4 stepDepth = stepBounds[uint3(gridX, gridY, gridZ)];
                precise float sliceOffset = product(asfloat(frame.Load4(frameBase + 2496u).z), float(int(gridZ)));
                precise float stepFade = product(asfloat(gridParams.y),
                    (-1.0f + exp2(product(asfloat(gridParams.x), nextDistance))));
                precise float depthOffset = mad((-1.0f + exp2(product(asfloat(gridSize.w),
                    sliceOffset))), -(asfloat(frame.Load4(frameBase + 2512u).x)), nextDistance);
                precise float budgetCost = saturate(mad(-(saturate((1.0f - asfloat(stepBudget)))),
                    stepFraction, stepMask.x));
                precise float proposed = product(mad((asfloat(stepParams.z) - 1.0f),
                    budgetCost, 1.0f), mad(saturate(stepFade), stepRange, 0.1f));
                precise float available = product(mad(0.1f, opacity, 1.0f), (stepDepth.x - max(0.0f, depthOffset)));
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
        precise float invRange = 1 / asfloat(volume.Load(volumeBase + 576));
        int begin = sliceFor(previousSliceDepth, invRange, asfloat(sliceParams.xy));
        if (begin < 68)
        {
            int last = sliceFor(farDepth, invRange, asfloat(sliceParams.xy));
            if (!storeSlices(volumeScatter, volumeThroughput, cell, begin, 68, last,
                             scatter, transmission))
                return;
        }
    }

    precise float scale = scaleForCutoff(1 / (1 - cutoff));
    transmission = saturate(product3(scale, transmission - cutoff));
    precise float motionWeight = totalWeight;
    precise float2 fade = asfloat(frame.Load2(frameBase + 2576));
    if ((asfloat(camera.Load(cameraBase + 56)) < distanceAlongRay) & (boundary > 0))
    {
        precise float2 offset = asfloat(view.Load2(viewBase + 1772));
        precise float2 extent = asfloat(view.Load2(viewBase + 1760));
        precise float2 uv = mad(extent, mad(distanceAlongRay, directionWS.xy, negativeOrigin.xy), offset);
        precise float3 light = product3(asfloat(exposure.Load(exposureBase + 8)), skyMap.SampleLevel(s0, uv, 0).xyz);
        precise float weight = max(max(light.x, light.y), light.z);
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
    precise float fallback = filteredDepth > nearDepth ? min(filteredDepth, surface.y) : surface.y;
    precise float depth = (totalWeight > 0) | (totalWeight < 0) ? weightedDepth : fallback;
    precise float3 world = mad(depth, directionWS, negativeOrigin);
    precise float3 velocity = motionWeight > 0 ? product3(weightedMotion, 1 / motionWeight) : 0;
    precise float3 pos = asfloat(eyePosition.xyz) + (world + velocity);
    precise float3 prevX = asfloat(origin.Load4(originBase + 416).xyw);
    precise float3 prevY = asfloat(origin.Load4(originBase + 432).xyw);
    precise float3 prevZ = asfloat(origin.Load4(originBase + 448).xyw);
    precise float3 prevW = asfloat(origin.Load4(originBase + 464).xyw);
    precise float3 projected = prevW + mad(prevZ, pos.z, mad(prevY, pos.y, product3(prevX, pos.x)));
    precise float2 ndc = float2(product(projected.x, 1 / projected.z), product(projected.y, 1 / projected.z));
    precise float2 delta = mad(float2(0.5f, -0.5f), ndc, 0.5f - float2(uvX, uvY));

    precise float multiplier = asfloat(exposure.Load(exposureBase + 4));
    precise float3 color = product3(multiplier, scatter);
    precise float luma = mad(0.0721f, color.z, mad(0.2125f, color.x, product(0.7154f, color.y)));
    fullColor[pixel] = float4(color, 0);
    precise float3 materialResult = product3(multiplier, useMaterial ? materialScatter : scatter);
    materialColor[pixel] = float4(materialResult, 0);
    fullThroughput[pixel] = float4(transmission, 0);
    materialThroughput[pixel] = float4(materialTransmission, 0);
    precise float inverseSteps = 1 / max(1, steps);
    precise float averageWeight = product(totalWeight, inverseSteps);
    motionOut[pixel] = float4(delta, weightedDepth, averageWeight);

    // Only the first channel belongs to this pass.
    densityOut[pixel] = float4(max(1e-6f, maxDensity), densityOut[pixel].yzw);
    precise float4 history = luminanceOut[pixel];
    precise float remaining = max(max(transmission.x, transmission.y), transmission.z);
    luminanceOut[pixel] = float4(mad(history.x, remaining, luma), history.yzw);
    clearOut[pixel] = 0;
}
