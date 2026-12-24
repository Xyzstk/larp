#include "fast_math.hlsli"
#include "view_heap_layout.hlsli"

// Foliage G-buffer pass: view-angle alpha cutoff, voxel-grid occlusion,
// tangent-space normal mapping with quad-derivative roughness AA, dithered
// alpha discard, octahedral normal encoding, and screen-space motion vectors.

cbuffer UserData : register(b0) { uint4 ud[5]; }
ByteAddressBuffer tables : register(t252, space1);
ByteAddressBuffer shifts : register(t253, space1);

struct PSInput
{
    noperspective float4 pos : SV_Position;
    float4 tc0 : TEXCOORD0;
    float3 tc1 : TEXCOORD1;
    float col3 : COLOR3;
    float3 tc11 : TEXCOORD11;
    float3 tc2 : TEXCOORD2;
    float3 tc3 : TEXCOORD3;
    float3 tc4 : TEXCOORD4;
    nointerpolation uint tc5 : TEXCOORD5;
    bool frontFace : SV_IsFrontFace;
    float4 col1 : COLOR1;
    float4 tc6 : TEXCOORD6;
    float3 bary : SV_Barycentrics;
};

struct PSOutput
{
    float4 rt0 : SV_Target0;
    float4 rt1 : SV_Target1;
    float2 rt2 : SV_Target2;
};

struct RawBuf
{
    ByteAddressBuffer buf;
    uint base;
};

RawBuf loadRawBuf(uint tableAddr)
{
    uint word = tables.Load((tableAddr >> 5u) << 2u);
    bool hi = (word >> 31u) != 0u;
    uint slot = min(hi ? HEAP_VIEW_SLOT : (word & 0x0fffffffu), NULL_SLOT);
    uint base = hi ? ((word << 4u) | ((word >> 26u) & 12u))
                   : shifts.Load(min(word & 0xcfffffffu, 2097151u) << 2u);
    RawBuf r;
    r.buf = ResourceDescriptorHeap[slot];
    r.base = base;
    return r;
}

RawBuf loadCbv(uint tableAddr)
{
    uint word = tables.Load((tableAddr >> 5u) << 2u);
    bool hi = (word >> 31u) != 0u;
    uint slot = min(hi ? HEAP_VIEW_SLOT : (word & 0x0fffffffu), NULL_SLOT);
    uint base = hi ? (word << 4u) : 0u;
    RawBuf r;
    r.buf = ResourceDescriptorHeap[slot];
    r.base = base;
    return r;
}

uint shiftedOffset(uint off, uint base)
{
    uint sum = off + base;
    return min(sum < base ? off : sum, 2147483584u);
}

LARP_PRECISE float exactRcp(float x)
{
#ifdef LARP_FAST_REPLACE
    return 1.0f / x;
#else
    LARP_PRECISE float r = 1.0f / x;
    uint xb = asuint(x);
    uint rb = asuint(r);
    uint xm = (xb & 0x007fffffu) | 0x00800000u;
    uint exp = ((xb >> 23u) & 255u) - 1u;
    if (exp <= 250u)
    {
        uint rm = (rb & 0x007fffffu) | 0x00800000u;
        int err = int(xm * rm);
        LARP_PRECISE float scale = (asfloat(rb & 0x7fffffffu) * asfloat(xb & 0x7f800000u)) * asfloat(0x34000000u);
        int delta = int(round(float(err) * scale));
        uint cand = rb - uint(delta);
        uint cm = (cand & 0x007fffffu) | 0x00800000u;
        int rem2 = int((xm * cm) << 1u);
        int xmS = int(xm);
        cand -= (rem2 > xmS) ? 1u : 0u;
        cand += (rem2 < -xmS) ? 1u : 0u;
        rb = cand;
    }
    return asfloat(rb);
#endif
}

LARP_PRECISE float exactFrac(float x)
{
#ifdef LARP_FAST_REPLACE
    return frac(x);
#else
    LARP_PRECISE float f = frac(x);
    return (f >= 1.0f) ? asfloat(0x3f7fffffu) : f;
#endif
}

LARP_PRECISE float exactMed3Zero(float x, float hi)
{
#ifdef LARP_FAST_REPLACE
    return clamp(x, 0.0f, hi);
#else
    LARP_PRECISE float mn = min(x, 0.0f);
    LARP_PRECISE float mx = max(x, 0.0f);
    bool isNan = ((asuint(x) & 0x7fffffffu) > 0x7f800000u) |
                 ((asuint(hi) & 0x7fffffffu) > 0x7f800000u);
    return isNan ? min(mn, hi) : max(mn, min(mx, hi));
#endif
}

PSOutput main(PSInput inp)
{
    uint baseRow = ud[4].y;
    uint4 rowA = ud[2u + baseRow];
    uint rootA = rowA.x;
    uint rootB = rowA.y;
    uint rootC = rowA.z;
    uint matOff = ud[3u + baseRow].z;

    RawBuf bufMat = loadRawBuf(rootA + 2752u);
    uint3 matTex = bufMat.buf.Load3(shiftedOffset(matOff, bufMat.base));
    uint tex0 = matTex.x;
    uint tex1 = matTex.y;
    uint tex2 = matTex.z;

    Texture2D<float4> albedoTex = ResourceDescriptorHeap[min(tex0 & 0x07ffffffu, TITLE_LIMIT)];
    SamplerState sampAlbedo = SamplerDescriptorHeap[82];
    float4 albedo = albedoTex.Sample(sampAlbedo, inp.tc0.xy);

    RawBuf bufB96 = loadRawBuf(rootB + 96u);
    uint objIdx = bufB96.buf.Load(20u + bufB96.base);

    RawBuf cbMat = loadCbv(rootC);
    uint4 row160 = cbMat.buf.Load4(cbMat.base + 160u);
    float fresnelExp = asfloat(row160.x);
    float fresnelMax = asfloat(row160.y);
    uint4 row144 = cbMat.buf.Load4(cbMat.base + 144u);
    float fresnelBase = asfloat(row144.w);

    RawBuf bufA2848 = loadRawBuf(rootA + 2848u);
    uint cellWord = bufA2848.buf.Load(shiftedOffset(objIdx * 48u + 36u, bufA2848.base));
    uint cellByteOff = (cellWord & 0xffffu) * 76u;

    bool keep = true;
    if ((fresnelExp < 0.0f || fresnelExp > 0.0f) || (fresnelBase < 0.0f || fresnelBase > 0.0f))
    {
        float3 q0 = QuadReadLaneAt(inp.tc11, 0);
        float3 q1 = QuadReadLaneAt(inp.tc11, 1);
        float3 q2 = QuadReadLaneAt(inp.tc11, 2);
        LARP_PRECISE float3 dx = q1 - q0;
        LARP_PRECISE float3 dy = q2 - q0;
        LARP_PRECISE float3 faceN;
        faceN.x = mad(dx.y, dy.z, -LARP_LEGACY_MUL(dx.z, dy.y));
        faceN.y = mad(dx.z, dy.x, -LARP_LEGACY_MUL(dx.x, dy.z));
        faceN.z = mad(dx.x, dy.y, -LARP_LEGACY_MUL(dx.y, dy.x));

        LARP_PRECISE float rView = rsqrt(mad(inp.tc11.z, inp.tc11.z,
                                             mad(inp.tc11.x, inp.tc11.x, inp.tc11.y * inp.tc11.y)));
        LARP_PRECISE float3 vNorm = float3(
            LARP_LEGACY_MUL(inp.tc11.x, rView),
            LARP_LEGACY_MUL(inp.tc11.y, rView),
            LARP_LEGACY_MUL(inp.tc11.z, rView));

        LARP_PRECISE float rFace1 = rsqrt(mad(faceN.z, faceN.z,
                                              mad(faceN.x, faceN.x, faceN.y * faceN.y)));
        LARP_PRECISE float3 nFace = float3(
            LARP_LEGACY_MUL(faceN.x, rFace1),
            LARP_LEGACY_MUL(faceN.y, rFace1),
            LARP_LEGACY_MUL(faceN.z, rFace1));
#ifndef LARP_FAST_REPLACE
        LARP_PRECISE float rFace2 = rsqrt(mad(nFace.z, nFace.z,
                                              mad(nFace.x, nFace.x, nFace.y * nFace.y)));
        nFace = float3(
            LARP_LEGACY_MUL(rFace2, nFace.x),
            LARP_LEGACY_MUL(rFace2, nFace.y),
            LARP_LEGACY_MUL(rFace2, nFace.z));
#endif
        LARP_PRECISE float ndotv = mad(-vNorm.z, nFace.z,
                                       mad(-vNorm.x, nFace.x, -LARP_LEGACY_MUL(vNorm.y, nFace.y)));
        LARP_PRECISE float fres = 1.0f - exp2(LARP_LEGACY_MUL(fresnelExp, log2(abs(ndotv))));
        LARP_PRECISE float thresh = min(fresnelMax, fresnelBase + fres);
        keep = !(thresh > saturate(albedo.a));
    }

    RawBuf bufA288 = loadRawBuf(rootA + 288u);
    uint voxelFlags = bufA288.buf.Load(40u + bufA288.base);
    RawBuf bufA800 = loadRawBuf(rootA + 800u);
    uint cellFlags = bufA800.buf.Load(min(cellByteOff + 72u + bufA800.base, 2147483584u));

    LARP_PRECISE float voxelAO = 1.0f;
    if ((voxelFlags & 1u) != 0u && (cellFlags & 16u) == 0u)
    {
        RawBuf cbCam = loadCbv(rootB + 384u);
        float3 camPos = asfloat(cbCam.buf.Load4(cbCam.base + 192u).xyz);
        uint boxCount = bufA800.buf.Load(min(cellByteOff + bufA800.base, 2147483584u));
        LARP_PRECISE float3 relPos = inp.tc4 - camPos;

        bool hit = false;
        uint hitDimX = 0u, hitDimY = 0u, hitDimZ = 0u, hitVoxelOff = 0u;
        LARP_PRECISE float hitDist = 0.0f;
        LARP_PRECISE float3 hitGrid = 0.0f;

        if (boxCount > 0u)
        {
            RawBuf bufA2272 = loadRawBuf(rootA + 2272u);
            LARP_PRECISE float voxelMaxDist = max(asfloat(bufA288.buf.Load(32u + bufA288.base)), 0.0f);
            uint limit = min(boxCount, 128u);
            for (uint i = 0u; i < limit; ++i)
            {
                uint boxIdx = bufA800.buf.Load(shiftedOffset(cellByteOff + 4u + (i << 2u), bufA800.base));
                uint boxBase = boxIdx * 84u;
                float4 m0 = asfloat(bufA2272.buf.Load4(shiftedOffset(boxBase + 4u, bufA2272.base)));
                float4 m1 = asfloat(bufA2272.buf.Load4(shiftedOffset(boxBase + 20u, bufA2272.base)));
                float4 m2 = asfloat(bufA2272.buf.Load4(shiftedOffset(boxBase + 36u, bufA2272.base)));
                uint4 m3 = bufA2272.buf.Load4(shiftedOffset(boxBase + 52u, bufA2272.base));
                float3 bmax = asfloat(bufA2272.buf.Load3(shiftedOffset(boxBase + 68u, bufA2272.base)));
                uint voxelOff = bufA2272.buf.Load(shiftedOffset(boxBase, bufA2272.base));

                uint dimX = m3.x & 1023u;
                uint dimY = (m3.x >> 10u) & 1023u;
                uint dimZ = (m3.x >> 20u) & 1023u;
                float3 fdim = float3(float(dimX), float(dimY), float(dimZ));
                float3 bmin = asfloat(m3.yzw);

                LARP_PRECISE float3 voxelSize = float3(
                    LARP_LEGACY_MUL(bmax.x - bmin.x, 1.0f / fdim.x),
                    LARP_LEGACY_MUL(bmax.y - bmin.y, 1.0f / fdim.y),
                    LARP_LEGACY_MUL(bmax.z - bmin.z, 1.0f / fdim.z));
                LARP_PRECISE float3 invVoxel = float3(
                    exactRcp(voxelSize.x),
                    exactRcp(voxelSize.y),
                    exactRcp(voxelSize.z));

                LARP_PRECISE float3 d = relPos - float3(m0.w, m1.w, m2.w);
                LARP_PRECISE float3 localP;
                localP.x = mad(m2.x, d.z, mad(m1.x, d.y, LARP_LEGACY_MUL(m0.x, d.x)));
                localP.y = mad(m2.y, d.z, mad(m1.y, d.y, LARP_LEGACY_MUL(m0.y, d.x)));
                localP.z = mad(m2.z, d.z, mad(m1.z, d.y, LARP_LEGACY_MUL(m0.z, d.x)));

                LARP_PRECISE float3 g = float3(
                    LARP_LEGACY_MUL(localP.x - bmin.x, invVoxel.x),
                    LARP_LEGACY_MUL(localP.y - bmin.y, invVoxel.y),
                    LARP_LEGACY_MUL(localP.z - bmin.z, invVoxel.z));

                LARP_PRECISE float dist;
                if (g.x >= 0.0f && g.y >= 0.0f && g.z >= 0.0f &&
                    g.x < fdim.x && g.y < fdim.y && g.z < fdim.z)
                {
                    LARP_PRECISE float3 edge = min(fdim - g, g);
                    LARP_PRECISE float3 s = float3(
                        LARP_LEGACY_MUL(voxelSize.x, edge.x),
                        LARP_LEGACY_MUL(voxelSize.y, edge.y),
                        LARP_LEGACY_MUL(voxelSize.z, edge.z));
                    dist = 0.0f - min(min(s.x, s.y), s.z);
                }
                else
                {
                    LARP_PRECISE float3 clamped = float3(
                        exactMed3Zero(g.x, fdim.x),
                        exactMed3Zero(g.y, fdim.y),
                        exactMed3Zero(g.z, fdim.z));
                    LARP_PRECISE float3 diff = float3(
                        LARP_LEGACY_MUL(voxelSize.x, g.x - clamped.x),
                        LARP_LEGACY_MUL(voxelSize.y, g.y - clamped.y),
                        LARP_LEGACY_MUL(voxelSize.z, g.z - clamped.z));
                    dist = sqrt(mad(diff.z, diff.z, mad(diff.y, diff.y, diff.x * diff.x)));
                }

                if (voxelOff != 0xffffffffu && dist <= voxelMaxDist)
                {
                    hit = true;
                    hitDimX = dimX;
                    hitDimY = dimY;
                    hitDimZ = dimZ;
                    hitVoxelOff = voxelOff;
                    hitDist = dist;
                    hitGrid = g;
                    break;
                }
            }
        }

        if (hit && hitDist <= 0.0f)
        {
            int3 baseCell = int3(floor(hitGrid));
            float falloffExp = asfloat(bufA288.buf.Load(12u + bufA288.base));
            LARP_PRECISE float3 halfMinusG = 0.5f - hitGrid;
            LARP_PRECISE float accumHit = 0.0f;
            LARP_PRECISE float accumTotal = 0.0f;

            for (int dx = -1; dx <= 1; ++dx)
            {
                int cx = baseCell.x + dx;
                LARP_PRECISE float ox = halfMinusG.x + float(cx);
                LARP_PRECISE float ox2 = ox * ox;
                bool okX = (uint)cx < hitDimX;
                for (int dy = -1; dy <= 1; ++dy)
                {
                    int cy = baseCell.y + dy;
                    LARP_PRECISE float oy = halfMinusG.y + float(cy);
                    LARP_PRECISE float oxy2 = mad(oy, oy, ox2);
                    bool okXY = okX && ((uint)cy < hitDimY);
                    for (int dz = -1; dz <= 1; ++dz)
                    {
                        int cz = baseCell.z + dz;
                        LARP_PRECISE float oz = halfMinusG.z + float(cz);
                        LARP_PRECISE float rad = sqrt(mad(oz, oz, oxy2));
                        LARP_PRECISE float w = exp2(LARP_LEGACY_MUL(
                            falloffExp,
                            log2(saturate(LARP_LEGACY_MUL(asfloat(0xbf2aaaabu), rad - 1.5f)))));
                        if (okXY && ((uint)cz < hitDimZ) && ((cx | cy | cz) >= 0))
                        {
                            uint lin = ((uint)cz * hitDimY + (uint)cy) * hitDimX + (uint)cx;
                            uint word = bufMat.buf.Load(shiftedOffset(
                                hitVoxelOff + ((lin >> 3u) & 0x1ffffffcu), bufMat.base));
                            if ((word & (1u << (lin & 31u))) != 0u)
                            {
                                accumHit = w + accumHit;
                            }
                        }
                        accumTotal = w + accumTotal;
                    }
                }
            }
            voxelAO = mad(-accumHit, 1.0f / accumTotal, 1.0f);
        }
    }

    Texture2D<float4> normalTex = ResourceDescriptorHeap[min(tex2 & 0x07ffffffu, TITLE_LIMIT)];
    SamplerState sampNormal = SamplerDescriptorHeap[75];
    float2 normalSample = normalTex.Sample(sampNormal, inp.tc0.xy).xy;

    Texture2D<float4> specTex = ResourceDescriptorHeap[min(tex1 & 0x07ffffffu, TITLE_LIMIT)];
    SamplerState sampSpec = SamplerDescriptorHeap[67];
    float4 specSample = specTex.Sample(sampSpec, inp.tc0.xy);

    float2 row32 = asfloat(cbMat.buf.Load4(cbMat.base + 32u).xy);
    float4 row128 = asfloat(cbMat.buf.Load4(cbMat.base + 128u));
    float normalScale = row128.y;
    float roughnessBoost = row128.z;
    float alphaScale = row128.w;

    LARP_PRECISE float faceSign = inp.frontFace ? 1.0f : -1.0f;
    LARP_PRECISE float3 baseNormal = float3(
        LARP_LEGACY_MUL(faceSign, inp.tc1.x),
        LARP_LEGACY_MUL(faceSign, inp.tc1.y),
        LARP_LEGACY_MUL(faceSign, inp.tc1.z));

    LARP_PRECISE float2 nXY = mad(normalSample, 2.0f, -1.0f);
    LARP_PRECISE float nZ = sqrt(max(asfloat(0x38d1b717u),
                                     mad(-nXY.x, nXY.x, mad(-nXY.y, nXY.y, 1.0f))));
    if (normalScale < 1.0f || normalScale > 1.0f)
    {
        nXY = float2(
            LARP_LEGACY_MUL(normalScale, nXY.x),
            LARP_LEGACY_MUL(normalScale, nXY.y));
    }

    LARP_PRECISE float3 worldN;
    worldN.x = mad(nXY.x, inp.tc2.x, mad(nXY.y, inp.tc3.x, LARP_LEGACY_MUL(baseNormal.x, nZ)));
    worldN.y = mad(nXY.x, inp.tc2.y, mad(nXY.y, inp.tc3.y, LARP_LEGACY_MUL(baseNormal.y, nZ)));
    worldN.z = mad(nXY.x, inp.tc2.z, mad(nXY.y, inp.tc3.z, LARP_LEGACY_MUL(baseNormal.z, nZ)));
    LARP_PRECISE float invLenN = rsqrt(mad(worldN.z, worldN.z,
                                           mad(worldN.x, worldN.x, worldN.y * worldN.y)));
    worldN = float3(
        LARP_LEGACY_MUL(worldN.x, invLenN),
        LARP_LEGACY_MUL(worldN.y, invLenN),
        LARP_LEGACY_MUL(worldN.z, invLenN));

    float3 qN0 = QuadReadLaneAt(worldN, 0);
    float3 qN1 = QuadReadLaneAt(worldN, 1);
    float3 qN2 = QuadReadLaneAt(worldN, 2);
    LARP_PRECISE float3 dNx = qN1 - qN0;
    LARP_PRECISE float3 dNy = qN2 - qN0;
    LARP_PRECISE float variance =
        mad(dNy.z, dNy.z, mad(dNy.x, dNy.x, dNy.y * dNy.y)) +
        mad(dNx.z, dNx.z, mad(dNx.x, dNx.x, dNx.y * dNx.y));

    LARP_PRECISE float invLenV = rsqrt(mad(inp.tc4.z, inp.tc4.z,
                                           mad(inp.tc4.x, inp.tc4.x, inp.tc4.y * inp.tc4.y)));
    LARP_PRECISE float3 viewDir = float3(
        LARP_LEGACY_MUL(inp.tc4.x, invLenV),
        LARP_LEGACY_MUL(inp.tc4.y, invLenV),
        LARP_LEGACY_MUL(inp.tc4.z, invLenV));
    LARP_PRECISE float ndotv = mad(-worldN.z, viewDir.z,
                                   mad(worldN.x, -viewDir.x, -LARP_LEGACY_MUL(worldN.y, viewDir.y)));
    LARP_PRECISE float fres1 = saturate(1.0f - ndotv);
    LARP_PRECISE float fres2 = fres1 * fres1;
    LARP_PRECISE float fres4 = fres2 * fres2;
    LARP_PRECISE float fres8 = fres4 * fres4;
    LARP_PRECISE float fres10 = LARP_LEGACY_MUL(fres8, fres2);

    RawBuf bufB224 = loadRawBuf(rootB + 224u);
    float2 jitter = asfloat(bufB224.buf.Load2(68u + bufB224.base));
    RawBuf bufA1760 = loadRawBuf(rootA + 1760u);
    float specRoughnessScale = asfloat(bufA1760.buf.Load(1568u + bufA1760.base));

    LARP_PRECISE float aaTerm = sqrt(min(
        asfloat(0x3e3851ecu),
        LARP_LEGACY_MUL(LARP_LEGACY_MUL(asfloat(0x3e22f983u), variance), specRoughnessScale + 1.0f)));
    LARP_PRECISE float roughness = saturate(
        mad(fres10, mad(roughnessBoost + 1.0f, specSample.y, -specSample.y), specSample.y) + aaTerm);

    LARP_PRECISE float luma = mad(asfloat(0x3d93a92au), albedo.b,
                                  mad(asfloat(0x3e59999au), albedo.r,
                                      LARP_LEGACY_MUL(asfloat(0x3f372474u), albedo.g)));
    LARP_PRECISE float tintLuma = LARP_LEGACY_MUL(row32.y, luma);
    LARP_PRECISE float tintFactor = LARP_LEGACY_MUL(row32.x, LARP_LEGACY_MUL(specSample.w, inp.col1.a));
    LARP_PRECISE float3 outColor = mad(mad(tintLuma, inp.col1.rgb, -albedo.rgb), tintFactor, albedo.rgb);

    LARP_PRECISE float invW = 1.0f / inp.tc6.w;
    LARP_PRECISE float2 mv = mad(jitter, 0.5f, mad(inp.tc6.xy, invW, -inp.pos.xy));
    int matId = int(LARP_LEGACY_MUL(10.0f, inp.tc0.y));
    LARP_PRECISE float specAlpha = LARP_LEGACY_MUL(alphaScale, albedo.a);
    LARP_PRECISE float alphaFade = LARP_LEGACY_MUL(voxelAO, inp.col3);
    LARP_PRECISE float invSpec = 1.0f - specSample.x;

    if ((cellFlags & 2u) == 0u && row144.z != 0u)
    {
        float2 fadeParams = asfloat(bufA1760.buf.Load2(1512u + bufA1760.base));
        LARP_PRECISE float t = saturate(LARP_LEGACY_MUL(fadeParams.y, inp.pos.w - fadeParams.x));
        alphaFade = LARP_LEGACY_MUL(t, alphaFade);
        LARP_PRECISE float t3 = LARP_LEGACY_MUL(t * t, t);
        matId = int(LARP_LEGACY_MUL(t3, float(matId)));
        mv = float2(LARP_LEGACY_MUL(t3, mv.x), LARP_LEGACY_MUL(t3, mv.y));
    }

    uint frameCounter = bufA1760.buf.Load(1520u + bufA1760.base);
    RawBuf bufA1600 = loadRawBuf(rootA + 1600u);
    float4 ditherRow = asfloat(bufA1600.buf.Load4(608u + bufA1600.base));
    float ditherParam0 = ditherRow.x;
    float ditherParam1 = ditherRow.w;
    RawBuf bufB32 = loadRawBuf(rootB + 32u);
    bool ditherMode = bufB32.buf.Load(32u + bufB32.base) != 0u;

    float seed = float((frameCounter + ((uint)matId << 4u) + 9u) & 63u);
    LARP_PRECISE float px = mad(asfloat(0x40b2d2d8u), seed, inp.pos.x);
    LARP_PRECISE float py = mad(asfloat(0x40b2d2d8u), seed, inp.pos.y);
    LARP_PRECISE float h1 = exactFrac(mad(asfloat(0x3d897143u), px, LARP_LEGACY_MUL(asfloat(0x3bbf4590u), py)));
    LARP_PRECISE float h2 = exactFrac(LARP_LEGACY_MUL(asfloat(0x4253ee82u), h1));

    LARP_PRECISE float fadeInv = 1.0f - alphaFade;
    LARP_PRECISE float ditherMul = ditherMode
        ? LARP_LEGACY_MUL(ditherParam0, fadeInv)
        : mad(-ditherParam0, fadeInv, 1.0f);
    LARP_PRECISE float alphaTest = LARP_LEGACY_MUL(saturate(LARP_LEGACY_MUL(specAlpha, ditherParam1)), ditherMul);
    keep = keep && !(h2 > alphaTest);

    if (!keep)
    {
        discard;
    }

    LARP_PRECISE float invL1 = 1.0f / ((abs(worldN.y) + abs(worldN.x)) + abs(worldN.z));
    LARP_PRECISE float octX = LARP_LEGACY_MUL(worldN.x, invL1);
    LARP_PRECISE float octY = LARP_LEGACY_MUL(worldN.y, invL1);
    LARP_PRECISE float octZ = saturate(LARP_LEGACY_MUL(worldN.z, -invL1));
    LARP_PRECISE float encX = mad(mad(worldN.x, invL1, (octX >= 0.0f) ? octZ : -octZ), 0.5f, 0.5f);
    LARP_PRECISE float encY = mad(mad(worldN.y, invL1, (octY >= 0.0f) ? octZ : -octZ), 0.5f, 0.5f);

    LARP_PRECISE float invRoughness = 1.0f - roughness;
    PSOutput outp;
    outp.rt0 = float4(outColor, invRoughness);
    outp.rt1 = float4(encX, encY, invSpec, 0.0f);
    outp.rt2 = mv;
    return outp;
}
