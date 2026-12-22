#include "view_heap_layout.hlsli"

// Five-tap cubic reconstruction with a tiled noise layer.
cbuffer UserData : register(b0) { uint4 ud[3]; }
ByteAddressBuffer tables : register(t252, space1);
SamplerState linearClamp : register(s0);

uint entry(uint address) { return tables.Load((address >> 5) << 2); }
uint slot(uint address) { return min(entry(address) & 0xcfffffffu, NULL_SLOT); }
precise float product(float a, float b) { return (a == 0.0f) | (b == 0.0f) ? 0.0f : a * b; }

struct Axis
{
    float low, middle, high;
    float left, center, right, halfPhase, curve;
};

Axis coefficients(float position, float scale, float size)
{
    precise float uv = product(position, scale);
    precise float cell = floor(mad(uv, size, -0.5f));
    precise float t = mad(uv, size, -(cell + 0.5f));
    precise float square = t * t;
    precise float curve = mad(t, t, -t);
    precise float halfPhase = product(0.5f, t);
    precise float left = mad(t, t, -0.5f * mad(t, square, t));
    precise float center = mad(-halfPhase, curve, 1.0f) - left;
    precise float first = 1.0f + mad(1.5f, product(square, t), -product(2.5f, square));
    precise float middle = mad(center - first, 1.0f / center, cell + 0.5f);
    precise float inverse = 1.0f / size;
    Axis axis = { product(cell - 0.5f, inverse), product(middle, inverse), product(cell + 2.5f, inverse),
                  left, center, product(halfPhase, curve), halfPhase, curve };
    return axis;
}

precise float4 scaleTap(float4 value, float factor)
{
    return float4(product(value.x, factor), product(value.y, factor),
                  product(value.z, factor), product(value.w, factor));
}

precise float4 main(noperspective float4 position : SV_Position) : SV_Target0
{
    uint2 roots = ud[2 + ud[2].z].xy;
    uint word = entry(roots.y + 32);
    uint index = (word >> 31) ? HEAP_VIEW_SLOT : (word & 0x0fffffffu);
    uint base = (word >> 31) ? word << 4 : 0;
    ByteAddressBuffer data = ResourceDescriptorHeap[min(index, NULL_SLOT)];
    float2 size = asfloat(data.Load4(base).xy);
    float2 scale = asfloat(data.Load4(base + 16).zw);
    Axis x = coefficients(position.x, scale.x, size.x);
    Axis y = coefficients(position.y, scale.y, size.y);
    Texture2D<float4> image = ResourceDescriptorHeap[slot(roots.y)];
    Texture2DArray<float4> noise = ResourceDescriptorHeap[slot(roots.x + 672)];
    precise float left = product(y.center, x.left);
    precise float total = mad(x.center, mad(y.halfPhase, y.curve, y.left), left);
    total = mad(y.center, x.center, total);
    total = mad(y.center, x.right, total);
    precise float4 color = scaleTap(image.SampleLevel(linearClamp, float2(x.middle, y.low), 0),
                                         product(x.center, y.left));
    color = mad(image.SampleLevel(linearClamp, float2(x.low, y.middle), 0), left, color);
    color = mad(image.SampleLevel(linearClamp, float2(x.middle, y.middle), 0), product(y.center, x.center), color);
    color = mad(image.SampleLevel(linearClamp, float2(x.high, y.middle), 0), product(y.center, x.right), color);
    color = mad(image.SampleLevel(linearClamp, float2(x.middle, y.high), 0), product(x.center, y.right), color);
    color = scaleTap(color, 1.0f / total);
    uint layer = data.Load4(base + 176).w & 31;
    float3 amplitude = asfloat(data.Load4(base + 192).xyz);
    float grain = noise[uint3(uint2(position.xy) & 63, layer)].x;
    color.rgb = mad(amplitude, mad(grain, 2.0f, -1.0f), color.rgb);

    // Keep the conservative four-component position dependency in PSV0.
    // The unsigned minimum cannot exceed the maximum for any bit pattern.
    uint2 zw = asuint(position.zw);
    return min(zw.x, zw.y) <= max(zw.x, zw.y) ? color : 0;
}
