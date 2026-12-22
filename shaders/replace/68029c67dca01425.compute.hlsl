#include "view_heap_layout.hlsli"

// Resolve a masked depth pair into extinction or a jittered volume sample.
cbuffer UserData : register(b0) { uint4 ud[2]; }
ByteAddressBuffer tables : register(t252, space1);
ByteAddressBuffer shifts : register(t253, space1);
SamplerState linearClamp : register(s0);

uint entry(uint address) { return tables.Load((address >> 5) << 2); }
uint slot(uint address) { return min(entry(address) & 0xcfffffffu, NULL_SLOT); }
ByteAddressBuffer raw(uint word)
{
    uint index = (word >> 31) ? HEAP_VIEW_SLOT : (word & 0x0fffffffu);
    ByteAddressBuffer data = ResourceDescriptorHeap[min(index, NULL_SLOT)];
    return data;
}

uint bias(uint word)
{
    if (word >> 31)
        return (word << 4) | ((word >> 26) & 12);
    return shifts.Load(min(word & 0xcfffffffu, 2097151u) << 2);
}

precise float product(float a, float b) { return (a == 0.0f) | (b == 0.0f) ? 0.0f : a * b; }

// The integer multiplies consume 24 bits, but the additions wrap at 32 bits.
precise float2 jitter(uint2 pixel, uint seed)
{
    const uint mask = 0xffffffu;
    uint3 h = (uint3(pixel, seed) & mask) * 12616645u + 1013904223u;
    h.x += (h.y & mask) * (h.z & mask);
    h.y += (h.x & mask) * (h.z & mask);
    h.z += (h.x & mask) * (h.y & mask);
    h ^= h >> 12;
    h.x += (h.y & mask) * (h.z & mask);
    h.y += (h.x & mask) * (h.z & mask);
    return mad(float2(h.xy & mask), 1.0f / 16777216.0f, -0.5f);
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID)
{
    uint scene = ud[1].x;
    uint pass = ud[1].y;
    uint view = entry(scene + 288);
    uint viewBase = bias(view);
    uint2 size = raw(view).Load2(viewBase + 900);
    Texture2D<uint4> masks = ResourceDescriptorHeap[slot(scene + 2272)];
    uint2 tile = min(uint2(id.x, id.y >> 4), size - 1);
    bool masked = (masks[tile].x & (1u << (id.y & 15))) != 0;

    uint camera = entry(pass);
    uint cameraBase = bias(camera);
    float2 projection = asfloat(raw(camera).Load2(cameraBase + 8));
    Texture2D<float4> depth = ResourceDescriptorHeap[slot(scene + 1920)];
    precise float offset = projection.y + 1;
    precise float z = product(projection.x, 1 / (offset - depth[id.xy].x));
    if (masked)
    {
        Texture2D<float4> other = ResourceDescriptorHeap[slot(pass + 32)];
        z = min(z, product(projection.x, 1 / (offset - other[id.xy].x)));
    }

    uint frame = entry(scene + 3232);
    // Frame rows are aligned even when shifted raw views use sub-row offsets.
    uint base = (frame >> 31) ? frame << 4 : 0;
    precise float result;
    if (masked && (raw(frame).Load4(base + 1840).w & 1))
    {
        Buffer<float4> light = ResourceDescriptorHeap[slot(scene + 128)];
        float3 rgb = light.Load(0).xyz;
        float density = asfloat(raw(frame).Load4(base + 1936).z);
        precise float exponent = product(density, product(-1.44269504089f, z));
        result = 1 - exp2(product(exponent, max(max(rgb.x, rgb.y), rgb.z)));
    }
    else
    {
        float4 screen = asfloat(raw(camera).Load4(cameraBase + 68));
        precise float2 uv = float2(product(screen.z, float(id.x) + 0.5f),
                                        product(screen.w, float(id.y) + 0.5f));
        uint2 pixel = uint2(product(screen.x, uv.x), product(screen.y, uv.y));
        uint seed = raw(view).Load(viewBase + 1520);
        uint2 dims = raw(frame).Load4(base + 2896).xy;
        float range = asfloat(raw(frame).Load4(base + 1040).w);
        uint fog = entry(scene + 256);
        float2 curve = asfloat(raw(fog).Load2(bias(fog) + 592));
        precise float t = saturate(product(z, 1 / range));
        precise float slice = product(curve.x, log2(mad(curve.y, t, 1)));
        precise float2 coord = mad(jitter(pixel, seed), 4 * (1 / float2(dims)), uv);
        Texture3D<float4> volume = ResourceDescriptorHeap[slot(scene + 896)];
        result = volume.SampleLevel(linearClamp, float3(coord, slice), 0).x;
    }
    RWTexture2D<float4> output = ResourceDescriptorHeap[slot(pass + 64)];
    output[id.xy] = result;
}
