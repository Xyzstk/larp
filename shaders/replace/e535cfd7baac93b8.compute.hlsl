#include "view_heap_layout.hlsli"

// Resolve a 3x3 neighbourhood maximum and two weighted material bits.
cbuffer UserData : register(b0) { uint4 ud[2]; }
ByteAddressBuffer tables : register(t252, space1);
SamplerState linearClamp : register(s0);
SamplerState materialSampler : register(s1);

uint entry(uint address) { return tables.Load((address >> 5) << 2); }
uint slot(uint address) { return min(entry(address) & 0xcfffffffu, NULL_SLOT); }
precise float product(float a, float b) { return (a == 0.0f) | (b == 0.0f) ? 0.0f : a * b; }

// Preserve the source's half rounding, including overflow and NaN payloads.
uint packHalf(float value)
{
    uint bits = asuint(value);
    uint magnitude = bits & 0x7fffffffu;
    uint bounded = min(magnitude, 1199566848u);
    uint exponent = max(bounded >> 23, 113u);
    precise float rounded = asfloat(bounded) + asfloat((exponent + 13u) << 23);
    uint packed = asuint(rounded) - exponent * 8387584u;
    if (magnitude > 0x7f800000u)
        packed = ((magnitude >> 13) | 512u) + 108938240u;
    return (packed - 109167616u + ((bits >> 16) & 32768u)) & 65535u;
}

groupshared uint tile[100];

uint flags(float alpha)
{
    precise float scaled = product(255.0f, alpha);
    return uint(scaled);
}

precise float weight(uint4 a, uint3 b, uint bit)
{
    float4 x = float4((a >> bit) & 1);
    float3 y = float3((b >> bit) & 1);
    precise float sides = x.x + x.z + y.x + y.z;
    precise float result = mad(0.25f, y.y + x.w, mad(0.5f, sides, x.y)) * (2.0f / 7.0f);
    return result;
}

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex)
{
    uint pass = ud[1].y;
    uint word = entry(pass + 224);
    uint index = (word >> 31) ? HEAP_VIEW_SLOT : (word & 0x0fffffffu);
    uint base = (word >> 31) ? word << 4 : 0;
    ByteAddressBuffer data = ResourceDescriptorHeap[min(index, NULL_SLOT)];
    float2 stepUV = asfloat(data.Load4(base).zw);
    uint2 local = uint2(lane & 7, lane >> 3);
    uint2 origin = group.xy * 8;
    uint2 pixel = origin + local;
    precise float2 uv = float2(product(stepUV.x, pixel.x + 0.5f), product(stepUV.y, pixel.y + 0.5f));

    // One word per sample avoids read-modify-write races between adjacent lanes.
    Texture2D<float4> source = ResourceDescriptorHeap[slot(pass + 32)];
    for (uint i = lane; i < 100; i += 64)
        tile[i] = packHalf(source[origin + uint2(i % 10, i / 10) - 1].x);
    GroupMemoryBarrierWithGroupSync();

    float peak = -3.402823466e38f;
    [unroll] for (uint y = 0; y < 3; ++y)
        [unroll] for (uint x = 0; x < 3; ++x)
            peak = max(peak, f16tof32(tile[(local.y + y) * 10 + local.x + x]));

    Texture2D<float4> motion = ResourceDescriptorHeap[slot(pass + 64)];
    Texture2D<float4> mask = ResourceDescriptorHeap[slot(pass + 96)];
    Texture2D<float4> history = ResourceDescriptorHeap[slot(pass + 128)];
    Texture2D<float4> material = ResourceDescriptorHeap[slot(ud[1].x + 480)];
    float2 velocity = motion[pixel].xy;
    float2 delta = float2(product(stepUV.x, velocity.x), product(stepUV.y, velocity.y));
    precise float2 previous = mad(delta, any(abs(velocity) > 0.01f) ? 1.0f : 0.0f, uv);
    float4 m = mask.GatherRed(linearClamp, uv);
    float coverage = max(max(max(m.x, m.y), m.z), m.w);
    float4 a = material.GatherAlpha(materialSampler, mad(-0.5f, stepUV, uv));
    float3 b = material.GatherAlpha(materialSampler, mad(0.5f, stepUV, uv)).xyz;
    uint4 first = uint4(flags(a.x), flags(a.y), flags(a.z), flags(a.w));
    uint3 second = uint3(flags(b.x), flags(b.y), flags(b.z));
    uint enabled = data.Load4(base + 80).w;
    float limit = asfloat(data.Load4(base + 160).w);
    precise float sampleValue = history.SampleLevel(linearClamp, previous, 0).x + 1.0f / 3.0f;
    precise float remaining = 1 - peak;
    float scaled = product(sampleValue, remaining);
    precise float result = mad(mad(-sampleValue, remaining, min(limit, scaled)), coverage, scaled);

    RWTexture2D<float4> masks = ResourceDescriptorHeap[slot(pass + 160)];
    RWTexture2D<float4> resolved = ResourceDescriptorHeap[slot(pass + 192)];
    masks[pixel] = float4((enabled & 1) ? weight(first, second, 5) : 0, peak, coverage,
                          (enabled & 2) ? weight(first, second, 6) : 0);
    resolved[pixel] = result.xxxx;
}
