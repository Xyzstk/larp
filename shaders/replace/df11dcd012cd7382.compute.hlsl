#include "fast_math.hlsli"
#include "view_heap_layout.hlsli"

// Temporal resolve with 10x10 shared-memory YCoCg/Lab tile, Catmull-Rom history
// sampling, variance clipping, anti-flicker history, and dual mask reprojection.
cbuffer UserData : register(b0) { uint4 ud[2]; }
ByteAddressBuffer tables : register(t252, space1);
ByteAddressBuffer shifts : register(t253, space1);
SamplerState linearClamp : register(s0);
SamplerState pointClamp : register(s1);

uint entry(uint table, uint offset) { return tables.Load(((table + offset) >> 5) << 2); }
uint slot(uint e) { return min(e & 0xcfffffffu, NULL_SLOT); }
ByteAddressBuffer raw(uint e)
{
    ByteAddressBuffer b = ResourceDescriptorHeap[min(int(e) < 0 ? HEAP_VIEW_SLOT : (e & 0x0fffffffu), NULL_SLOT)];
    return b;
}
uint bias(uint e)
{
    return int(e) < 0 ? ((e << 4) | ((e >> 26) & 12)) : shifts.Load(min(e & 0xcfffffffu, 2097151u) << 2);
}
uint rowBase(uint e) { return int(e) < 0 ? e << 4 : 0; }

#ifdef LARP_FAST_REPLACE
float product(float a, float b) { return LARP_LEGACY_MUL(a, b); }
#else
precise float product(float a, float b) { return ((a == 0.0f) | (b == 0.0f)) ? 0.0f : a * b; }
#endif

LARP_PRECISE float2 product2(float2 a, float2 b) { return float2(product(a.x, b.x), product(a.y, b.y)); }
LARP_PRECISE float3 product3(float3 a, float3 b) { return float3(product2(a.xy, b.xy), product(a.z, b.z)); }
LARP_PRECISE float4 product4(float4 a, float4 b) { return float4(product3(a.xyz, b.xyz), product(a.w, b.w)); }

LARP_PRECISE float median3(float a, float b, float c)
{
#ifdef LARP_FAST_REPLACE
    return fastMedian(a, b, c);
#else
    LARP_PRECISE float lo = min(a, b);
    LARP_PRECISE float hi = max(a, b);
    return (isnan(a) | isnan(b) | isnan(c)) ? min(lo, c) : max(lo, min(hi, c));
#endif
}

int clampCoord(int v, int hi)
{
    return max(min(v, 0), min(max(v, 0), hi));
}

// Compute perceptual Lab lightness with Helmholtz-Kohlrausch chroma adjustment.
LARP_PRECISE float perceptualLightness(float3 rgb)
{
    LARP_PRECISE float x = mad(asfloat(0x3e38c49cu), rgb.b, mad(asfloat(0x3eb71437u), rgb.g, product(asfloat(0x3ed32d7cu), rgb.r)));
    LARP_PRECISE float y = mad(asfloat(0x3d93d07du), rgb.b, mad(asfloat(0x3f371437u), rgb.g, product(asfloat(0x3e59c6edu), rgb.r)));
    LARP_PRECISE float z = mad(asfloat(0x3f734721u), rgb.b, mad(asfloat(0x3df41aefu), rgb.g, product(asfloat(0x3c9e6221u), rgb.r)));

    LARP_PRECISE float xn = product(asfloat(0x3f86ae1du), x);
    LARP_PRECISE float zn = product(asfloat(0x3f6b1f0au), z);

    const float thresh = asfloat(0x3c1118c2u);
    const float oneThird = asfloat(0x3eaaaaabu);
    const float offset = asfloat(0x3e0d3dcbu);

    LARP_PRECISE float fx = (thresh < xn) ? exp2(product(oneThird, log2(abs(xn)))) : mad(asfloat(0x41031822u), x, offset);
    LARP_PRECISE float fy = (thresh < y) ? exp2(product(oneThird, log2(abs(y)))) : mad(asfloat(0x40f92f1bu), y, offset);
    LARP_PRECISE float fz = (thresh < zn) ? exp2(product(oneThird, log2(abs(zn)))) : mad(asfloat(0x40e4dc74u), z, offset);

    LARP_PRECISE float a = product(500.0f, fx - fy);
    LARP_PRECISE float b = product(200.0f, fy - fz);

#ifdef LARP_FAST_REPLACE
    float ang = ((a == 0.0f) & (b == 0.0f)) ? asfloat(0x3fc90fdbu) : atan2(b, a);
    float hueDeg = (ang >= 0.0f) ? (asfloat(0x42652ee0u) * ang) : mad(ang, asfloat(0x42652ee0u), 360.0f);
    float turns = frac((hueDeg - 90.0f) * asfloat(0x3ab60b60u));
    float s = sin(turns * asfloat(0x40c90fdbu));
#else
    LARP_PRECISE float ratio = product(b, 1.0f / a);
    LARP_PRECISE float absRatio = abs(ratio);
    bool gt1 = !(absRatio <= 1.0f);
    LARP_PRECISE float r = gt1 ? (1.0f / absRatio) : absRatio;
    LARP_PRECISE float r2 = r * r;
    LARP_PRECISE float poly = mad(mad(mad(mad(r2, asfloat(0x3caaae5fu), asfloat(0xbdae5a36u)), r2, asfloat(0x3e3876e2u)), r2, asfloat(0xbea91d04u)), r2, asfloat(0x3f7ff738u));
    LARP_PRECISE float ang = gt1 ? mad(-r, poly, asfloat(0x3fc90fdbu)) : (r * poly);
    if (!(0.0f <= ratio))
        ang = asfloat(asuint(ang) ^ 0x80000000u);
    if ((a < 0.0f) & (b >= 0.0f))
        ang = asfloat(0x40490fdbu) + ang;
    if ((a < 0.0f) & (b < 0.0f))
        ang = asfloat(0xc0490fdbu) + ang;
    if ((a == 0.0f) & (b < 0.0f))
        ang = asfloat(0xbfc90fdbu);
    if ((a == 0.0f) & (b >= 0.0f))
        ang = asfloat(0x3fc90fdbu);

    LARP_PRECISE float hueDeg = (ang >= 0.0f) ? product(asfloat(0x42652ee0u), ang) : mad(ang, asfloat(0x42652ee0u), 360.0f);
    LARP_PRECISE float angleArg = hueDeg - 90.0f;
    LARP_PRECISE float rawTurns = product(asfloat(0x3ab60b60u), angleArg);
    LARP_PRECISE float fracTurns = mad(asfloat(0x3ab60b60u), angleArg, -trunc(rawTurns));
    LARP_PRECISE float redTurns = (fracTurns == 0.0f) ? fracTurns : (fracTurns - round(fracTurns));
    LARP_PRECISE float s = (abs(redTurns) == 0.5f) ? 0.0f : sin(redTurns * asfloat(0x40c90fdbu));
#endif

    LARP_PRECISE float chroma = sqrt(mad(b, b, a * a));
    LARP_PRECISE float lightness = mad(fy, 116.0f, -16.0f);
    LARP_PRECISE float hkWeight = max(0.0f, mad(fy, asfloat(0xc039999au), asfloat(0x4039999au)));
    LARP_PRECISE float adjusted = mad(product(hkWeight, chroma), mad(abs(s), asfloat(0x3ded9168u), asfloat(0x3dae147bu)), lightness);
    return product(asfloat(0x3c23d70au), adjusted);
}

groupshared float tileDepth[100];
groupshared float4 tileYCoCg[100];
groupshared float tileLabL[100];

[WaveSize(32)]
[numthreads(64, 1, 1)]
void main(uint3 group : SV_GroupID, uint lane : SV_GroupIndex)
{
    uint sceneTable = ud[1].x;
    uint passTable = ud[1].y;
    uint2 local = uint2(lane & 7u, (lane >> 3u) & 7u);
    uint2 origin = group.xy * 8u;
    uint2 pixel = origin + local;

    Texture2D<float4> exposureTex = ResourceDescriptorHeap[slot(entry(passTable, 288u))];
    float exposureFactor = exposureTex.Load(int3(0, 0, 0)).x;

    uint cfgEntry = entry(passTable, 704u);
    ByteAddressBuffer cfgBuf = raw(cfgEntry);
    uint cfgBase = rowBase(cfgEntry);

    uint4 cfg176 = cfgBuf.Load4(cfgBase + 176u);
    float maxGammaCap = asfloat(cfg176.x);
    LARP_PRECISE float toneScale = mad(asfloat(cfg176.y), exposureFactor, asfloat(cfg176.z));

    uint expEntry = entry(sceneTable, 128u);
    ByteAddressBuffer expBuf = raw(expEntry);
    uint expBase = bias(expEntry);
    float2 exposurePair = asfloat(expBuf.Load2(expBase));
    float exposureMul = exposurePair.x;
    float invExposureMul = exposurePair.y;

    Texture2D<float4> colorSrc = ResourceDescriptorHeap[slot(entry(passTable, 224u))];
    Texture2D<float4> depthSrc = ResourceDescriptorHeap[slot(entry(passTable, 128u))];

    [loop] for (uint i = lane; i < 100u; i += 64u)
    {
        uint ty = i / 10u;
        uint tx = i - ty * 10u;
        int2 sampleCoord = int2(origin) - 1 + int2(tx, ty);
        float4 rawColor = colorSrc.Load(int3(sampleCoord, 0));
        float rawDepth = depthSrc.Load(int3(sampleCoord, 0)).x;

        LARP_PRECISE float4 c = max(0.0f, product4(exposureMul.xxxx, rawColor));
        LARP_PRECISE float3 sc = product3(c.rgb, toneScale.xxx);

        LARP_PRECISE float rQuarter = product(0.25f, c.r);
        LARP_PRECISE float cg = mad(-0.25f, c.b, mad(c.g, 0.5f, -rQuarter));
        LARP_PRECISE float co = (c.r - c.b) * 0.5f;
        LARP_PRECISE float y = mad(0.25f, c.b + c.r, product(0.5f, c.g));

#ifdef LARP_FAST_REPLACE
        float invTone = rcp(mad(y, toneScale, 1.0f));
#else
        LARP_PRECISE float invTone = 1.0f / mad(y, toneScale, 1.0f);
#endif
        uint idx = tx * 10u + ty;
        tileYCoCg[idx] = float4(product(invTone, y), product(co, invTone), product(invTone, cg), c.a);
        tileLabL[idx] = perceptualLightness(sc);
        tileDepth[idx] = rawDepth;
    }

    float4 srcRect = asfloat(cfgBuf.Load4(cfgBase));
    float4 dstRect = asfloat(cfgBuf.Load4(cfgBase + 32u));
    float4 camPos = asfloat(cfgBuf.Load4(cfgBase + 48u));

    GroupMemoryBarrierWithGroupSync();

    uint4 cfg160 = cfgBuf.Load4(cfgBase + 160u);
    float motionThresh = abs(asfloat(cfg160.x));
    uint flickerEnable = cfg160.y;
    uint4 cfg96 = cfgBuf.Load4(cfgBase + 96u);
    uint resetFlag = cfg96.x;
    uint encodeRgb9e5Flag = cfg96.z;
    float w0 = asfloat(cfg96.w);
    float4 w14 = asfloat(cfgBuf.Load4(cfgBase + 112u));
    float4 w58 = asfloat(cfgBuf.Load4(cfgBase + 128u));
    uint4 cfg80 = cfgBuf.Load4(cfgBase + 80u);

#ifdef LARP_FAST_REPLACE
    float2 invDstDims = rcp(dstRect.xy);
#else
    LARP_PRECISE float2 invDstDims = 1.0f / dstRect.xy;
#endif
    LARP_PRECISE float2 uv = product2(dstRect.zw, float2(pixel) + 0.5f);
    LARP_PRECISE float2 srcPosF = product2(srcRect.xy, uv);
    int2 srcCoord = int2(floor(srcPosF));
    int2 maxSrc = int2(srcRect.xy - 1.0f);

    int cx[3] = { clampCoord(srcCoord.x - 1, maxSrc.x), clampCoord(srcCoord.x, maxSrc.x), clampCoord(srcCoord.x + 1, maxSrc.x) };
    int cy[3] = { clampCoord(srcCoord.y - 1, maxSrc.y), clampCoord(srcCoord.y, maxSrc.y), clampCoord(srcCoord.y + 1, maxSrc.y) };

    float w[9] = { w0, w14.x, w14.y, w14.z, w14.w, w58.x, w58.y, w58.z, w58.w };
    float4 nb[9];
    float d[9];
    float lab[9];
    [unroll] for (uint ix = 0u; ix < 3u; ++ix)
    {
        [unroll] for (uint iy = 0u; iy < 3u; ++iy)
        {
            uint k = ix * 3u + iy;
            uint tidx = (local.x + ix) * 10u + (local.y + iy);
            nb[k] = tileYCoCg[tidx];
            d[k] = tileDepth[tidx];
            lab[k] = tileLabL[tidx];
        }
    }

    // 3x3 depth dilation for closest surface motion vector.
    float maxDepth = -3.402823466e38f;
    int2 dilatedCoord = int2(0, 0);
    [unroll] for (uint ix = 0u; ix < 3u; ++ix)
    {
        bool anyInCol = false;
        [unroll] for (uint iy = 0u; iy < 3u; ++iy)
        {
            float dk = d[ix * 3u + iy];
            bool gt = (ix == 0u && iy == 0u) ? (maxDepth < dk) : (dk > maxDepth);
            maxDepth = max(dk, maxDepth);
            if (gt)
                dilatedCoord.y = cy[iy];
            anyInCol |= gt;
        }
        if (anyInCol)
            dilatedCoord.x = cx[ix];
    }

    Texture2D<float4> reactiveTex = ResourceDescriptorHeap[slot(entry(passTable, 160u))];
    float4 reactiveSample = reactiveTex.SampleLevel(linearClamp, uv, 0.0f);

    Texture2D<float4> motionTex = ResourceDescriptorHeap[slot(entry(passTable, 320u))];
    float2 dilatedVelRaw = motionTex.Load(int3(dilatedCoord, 0)).xy;
    bool dilatedMoving = any(abs(dilatedVelRaw) > asfloat(0x3c23d70au));
    LARP_PRECISE float2 dilatedVel = product2(dilatedMoving ? 1.0f.xx : 0.0f.xx, dilatedVelRaw);

    float2 centerVelRaw = motionTex.Load(int3(srcCoord, 0)).xy;
    bool centerMoving = any(abs(centerVelRaw) > asfloat(0x3c23d70au));
    LARP_PRECISE float2 centerVel = product2(centerMoving ? 1.0f.xx : 0.0f.xx, centerVelRaw);

    bool isReactive = reactiveSample.w > 0.0f;
    LARP_PRECISE float2 dilatedVelUV = product2(srcRect.zw, dilatedVel);
    LARP_PRECISE float dilatedSpeed = sqrt(mad(dilatedVelUV.x, dilatedVelUV.x, dilatedVelUV.y * dilatedVelUV.y));
    bool useCenterMotion = (dilatedSpeed > motionThresh) | isReactive;
    int2 motionCoord = useCenterMotion ? srcCoord : dilatedCoord;
    float chosenDepth = useCenterMotion ? d[4] : maxDepth;
    float2 activeVel = useCenterMotion ? centerVel : dilatedVel;

    // 3x3 moments, min/max, and weighted filter in YCoCg + alpha.
    LARP_PRECISE float3 sum1 = nb[0].xyz;
    LARP_PRECISE float3 sum2 = nb[0].xyz * nb[0].xyz;
    LARP_PRECISE float3 minBox = min(3.402823466e38f.xxx, nb[0].xyz);
    LARP_PRECISE float3 maxBox = max(-3.402823466e38f.xxx, nb[0].xyz);
    LARP_PRECISE float4 filt = product4(w[0].xxxx, nb[0]);
    LARP_PRECISE float wSum = w[0];
    [unroll] for (uint k = 1u; k < 9u; ++k)
    {
        sum1 += nb[k].xyz;
        sum2 = mad(nb[k].xyz, nb[k].xyz, sum2);
        minBox = min(minBox, nb[k].xyz);
        maxBox = max(maxBox, nb[k].xyz);
        filt = mad(w[k].xxxx, nb[k], filt);
        wSum += w[k];
    }
    const float oneNinth = asfloat(0x3de38e39u);
    LARP_PRECISE float3 mean = product3(oneNinth.xxx, sum1);
    LARP_PRECISE float3 variance = mad(oneNinth.xxx, sum2, -(mean * mean));
    LARP_PRECISE float3 sigma = sqrt(abs(variance));

#ifdef LARP_FAST_REPLACE
    float invWSum = rcp(max(1.0f, wSum));
#else
    LARP_PRECISE float invWSum = 1.0f / max(1.0f, wSum);
#endif
    LARP_PRECISE float4 filtered = product4(filt, invWSum.xxxx);
    LARP_PRECISE float3 clampedFilt = float3(
        median3(filtered.x, minBox.x, maxBox.x),
        median3(filtered.y, minBox.y, maxBox.y),
        median3(filtered.z, minBox.z, maxBox.z)
    );

    LARP_PRECISE float2 prevUV = mad(srcRect.zw, activeVel, uv);
    LARP_PRECISE float2 motionUV = product2(srcRect.zw, float2(motionCoord));
    Texture2D<float4> confidenceTex = ResourceDescriptorHeap[slot(entry(passTable, 416u))];
    float confidence = confidenceTex.SampleLevel(linearClamp, motionUV, 0.0f).x;

    // 5-tap Catmull-Rom history reconstruction.
    LARP_PRECISE float2 samplePos = mad(dstRect.xy, prevUV, -0.5f);
    LARP_PRECISE float2 texPos1 = floor(samplePos) + 0.5f;
    LARP_PRECISE float2 f = mad(dstRect.xy, prevUV, -texPos1);
    LARP_PRECISE float2 f2 = f * f;
    LARP_PRECISE float2 f3 = product2(f2, f);
    LARP_PRECISE float2 wCR0 = mad(f, f, -(mad(f, f2, f) * 0.5f));
    LARP_PRECISE float2 wCR1 = mad(1.5f, f3, -product2(2.5f.xx, f2)) + 1.0f;
    LARP_PRECISE float2 halfF = product2(0.5f.xx, f);
    LARP_PRECISE float2 f2SubF = mad(f, f, -f);
    LARP_PRECISE float2 wCR3 = product2(halfF, f2SubF);
    LARP_PRECISE float2 wCR12 = mad(-halfF, f2SubF, 1.0f) - wCR0;
#ifdef LARP_FAST_REPLACE
    float2 invW12 = rcp(wCR12);
#else
    LARP_PRECISE float2 invW12 = 1.0f / wCR12;
#endif
    LARP_PRECISE float2 tc0 = product2(texPos1 - 1.0f, invDstDims);
    LARP_PRECISE float2 tc12 = product2(mad(wCR12 - wCR1, invW12, texPos1), invDstDims);
    LARP_PRECISE float2 tc3 = product2(texPos1 + 2.0f, invDstDims);

    LARP_PRECISE float cw0 = product(wCR12.x, wCR0.y);
    LARP_PRECISE float cw1 = product(wCR12.y, wCR0.x);
    LARP_PRECISE float cw2 = product(wCR12.y, wCR12.x);
    LARP_PRECISE float cw3 = product(wCR12.y, wCR3.x);
    LARP_PRECISE float cw4 = product(wCR12.x, wCR3.y);
    LARP_PRECISE float cwTotal = mad(wCR12.y, wCR3.x, mad(wCR12.y, wCR12.x, mad(wCR12.x, mad(halfF.y, f2SubF.y, wCR0.y), cw1)));
#ifdef LARP_FAST_REPLACE
    float invCwTotal = rcp(cwTotal);
#else
    LARP_PRECISE float invCwTotal = 1.0f / cwTotal;
#endif

    Texture2D<float4> historyTex = ResourceDescriptorHeap[slot(entry(passTable, 448u))];
    float4 h0 = historyTex.SampleLevel(linearClamp, float2(tc12.x, tc0.y), 0.0f);
    float4 h1 = historyTex.SampleLevel(linearClamp, float2(tc0.x, tc12.y), 0.0f);
    float4 h2 = historyTex.SampleLevel(linearClamp, float2(tc12.x, tc12.y), 0.0f);
    float4 h3 = historyTex.SampleLevel(linearClamp, float2(tc3.x, tc12.y), 0.0f);
    float4 h4 = historyTex.SampleLevel(linearClamp, float2(tc12.x, tc3.y), 0.0f);
    LARP_PRECISE float4 histAcc = mad(h4, cw4.xxxx, mad(h3, cw3.xxxx, mad(h2, cw2.xxxx, mad(h1, cw1.xxxx, product4(h0, cw0.xxxx)))));
    LARP_PRECISE float4 histRaw = max(0.0f, product4(histAcc, invCwTotal.xxxx));

    uint prevExpEntry = entry(sceneTable, 224u);
    float prevExpRatio = asfloat(raw(prevExpEntry).Load(bias(prevExpEntry)));
    LARP_PRECISE float3 histRgb = product3(prevExpRatio.xxx, histRaw.rgb);
    LARP_PRECISE float hCo = product(prevExpRatio, (histRaw.r - histRaw.b) * 0.5f);
    LARP_PRECISE float hCg = mad(-0.25f, histRgb.b, mad(histRgb.g, 0.5f, -product(0.25f, histRgb.r)));
    LARP_PRECISE float hY = mad(0.25f, product(prevExpRatio, histRaw.b + histRaw.r), product(0.5f, histRgb.g));
#ifdef LARP_FAST_REPLACE
    float hInvTone = rcp(mad(hY, toneScale, 1.0f));
#else
    LARP_PRECISE float hInvTone = 1.0f / mad(hY, toneScale, 1.0f);
#endif
    LARP_PRECISE float3 histYCoCg = float3(product(hY, hInvTone), product(hCo, hInvTone), product(hCg, hInvTone));

    // Temporal color difference confidence adjustment.
    LARP_PRECISE float3 diffToFilt = float3(
        mad(hY, hInvTone, -clampedFilt.x),
        mad(hCo, hInvTone, -clampedFilt.y),
        mad(hCg, hInvTone, -clampedFilt.z)
    );
    LARP_PRECISE float3 scaledDiff = product3(abs(diffToFilt), exposureFactor.xxx);
    LARP_PRECISE float diffLen = saturate(sqrt(mad(scaledDiff.z, scaledDiff.z, mad(scaledDiff.y, scaledDiff.y, scaledDiff.x * scaledDiff.x))) * 4.0f);
    LARP_PRECISE float reactiveDecay = mad(-product(0.5f, reactiveSample.x), diffLen, 1.0f);
    LARP_PRECISE float blendConf = product(reactiveDecay, confidence);

    // Camera reprojection for motion-disagreement and parallax checks.
    uint camEntry = entry(passTable, 0u);
    ByteAddressBuffer camBuf = raw(camEntry);
    uint camBase = bias(camEntry);
    float4 cam0 = asfloat(camBuf.Load4(camBase + 8u));
    float4 cam1 = asfloat(camBuf.Load4(camBase + 24u));
    float3 cam2 = asfloat(camBuf.Load4(camBase + 40u).xyz);

#ifdef LARP_FAST_REPLACE
    float linearZ = product(cam0.x, rcp((cam0.y + 1.0f) - chosenDepth));
#else
    LARP_PRECISE float linearZ = product(cam0.x, 1.0f / ((cam0.y + 1.0f) - chosenDepth));
#endif
    LARP_PRECISE float2 ndc = float2(mad(uv.x, 2.0f, -1.0f), mad(uv.y, -2.0f, 1.0f));
    LARP_PRECISE float3 rayDir = float3(
        mad(cam0.z, ndc.x, mad(cam0.w, ndc.y, cam1.x)),
        mad(cam1.y, ndc.x, mad(cam1.z, ndc.y, cam1.w)),
        mad(cam2.x, ndc.x, mad(ndc.y, cam2.y, cam2.z))
    );
    LARP_PRECISE float3 relPos = product3(rayDir, linearZ.xxx);
    LARP_PRECISE float3 worldPos = mad(rayDir, linearZ.xxx, camPos.xyz);

    uint reprojEntry = entry(passTable, 672u);
    ByteAddressBuffer reprojBuf = raw(reprojEntry);
    uint reprojBase = rowBase(reprojEntry);

    float4 rpR0 = asfloat(reprojBuf.Load4(reprojBase + 416u));
    float4 rpR1 = asfloat(reprojBuf.Load4(reprojBase + 432u));
    float4 rpR2 = asfloat(reprojBuf.Load4(reprojBase + 448u));
    float4 rpR3 = asfloat(reprojBuf.Load4(reprojBase + 464u));
    LARP_PRECISE float3 clipRel = mad(rpR2.xyw, relPos.z, mad(rpR1.xyw, relPos.y, product3(rpR0.xyw, relPos.x))) + rpR3.xyw;
#ifdef LARP_FAST_REPLACE
    float invClipRelW = rcp(clipRel.z);
#else
    LARP_PRECISE float invClipRelW = 1.0f / clipRel.z;
#endif
    LARP_PRECISE float2 reprojRelUV = float2(
        mad(product(clipRel.x, invClipRelW), 0.5f, 0.5f),
        mad(product(clipRel.y, invClipRelW), -0.5f, 0.5f)
    );

    float4 rpW0 = asfloat(reprojBuf.Load4(reprojBase + 352u));
    float4 rpW1 = asfloat(reprojBuf.Load4(reprojBase + 368u));
    float4 rpW2 = asfloat(reprojBuf.Load4(reprojBase + 384u));
    float4 rpW3 = asfloat(reprojBuf.Load4(reprojBase + 400u));
    LARP_PRECISE float3 clipW = mad(rpW2.xyw, worldPos.z, mad(rpW1.xyw, worldPos.y, product3(rpW0.xyw, worldPos.x))) + rpW3.xyw;
#ifdef LARP_FAST_REPLACE
    float invClipWW = rcp(clipW.z);
#else
    LARP_PRECISE float invClipWW = 1.0f / clipW.z;
#endif
    LARP_PRECISE float2 camDeltaUV = float2(
        mad(-0.5f, product(clipW.x, invClipWW), mad(dstRect.z, float(pixel.x) + 0.5f, -0.5f)),
        mad(0.5f, product(clipW.y, invClipWW), mad(dstRect.w, float(pixel.y) + 0.5f, -0.5f))
    );

    LARP_PRECISE float2 reprojDiffSrc = product2(srcRect.xy, prevUV - reprojRelUV);
    LARP_PRECISE float2 reprojDiffRef = product2(srcRect.zw, product2(float2(2560.0f, 1440.0f), reprojDiffSrc));
    LARP_PRECISE float reprojSpeed = max(asfloat(0x358637bdu), sqrt(mad(reprojDiffRef.x, reprojDiffRef.x, reprojDiffRef.y * reprojDiffRef.y)));

    LARP_PRECISE float2 camDeltaSrc = product2(srcRect.xy, camDeltaUV);
    LARP_PRECISE float2 camDeltaRef = product2(srcRect.zw, product2(float2(2560.0f, 1440.0f), camDeltaSrc));
    LARP_PRECISE float camSpeed = max(asfloat(0x358637bdu), sqrt(mad(camDeltaRef.x, camDeltaRef.x, camDeltaRef.y * camDeltaRef.y)));
    LARP_PRECISE float camSpeedSat = saturate(product(asfloat(0x3d4ccccdu), camSpeed));

    Texture2D<uint4> stencilTex = ResourceDescriptorHeap[slot(entry(sceneTable, 352u))];
    int2 srcCoordTrunc = int2(srcPosF);
    uint stencilVal = stencilTex.Load(int3(srcCoordTrunc, 0)).y;
    float speedLimit = ((stencilVal & 23u) == 16u) ? asfloat(0x3dcccccd) : 5.0f;
#ifdef LARP_FAST_REPLACE
    float reprojFactor = max(saturate(product(reprojSpeed, rcp(speedLimit))), camSpeedSat);
#else
    LARP_PRECISE float reprojFactor = max(saturate(product(reprojSpeed, 1.0f / speedLimit)), camSpeedSat);
#endif

    float baseGamma = isReactive ? 1.0f : (((cfg80.w >> 2u) & 1u) == 1u ? 2.5f : 2.0f);
    float minGamma = isReactive ? 0.5f : 1.0f;
    LARP_PRECISE float gamma = mad(reprojFactor, minGamma - baseGamma, baseGamma);

    Texture2D<float4> disoccTex = ResourceDescriptorHeap[slot(entry(passTable, 352u))];
    float4 disocc4 = disoccTex.GatherRed(linearClamp, uv);
    float disoccMax = max(max(max(disocc4.x, disocc4.y), disocc4.z), disocc4.w);
    LARP_PRECISE float disoccWeight = saturate(product(10.0f, disoccMax));
    gamma = mad(disoccWeight, 0.5f - gamma, gamma);
    gamma = mad(min(maxGammaCap, gamma) - gamma, reactiveSample.z, gamma);

    float reactiveFloat = isReactive ? 1.0f : 0.0f;
    LARP_PRECISE float camDeltaLen = saturate(product(sqrt(mad(camDeltaSrc.x, camDeltaSrc.x, camDeltaSrc.y * camDeltaSrc.y)), reactiveFloat));
    gamma = mad(0.25f - gamma, camDeltaLen, gamma);

    float4 cfg144 = asfloat(cfgBuf.Load4(cfgBase + 144u));
    float minBlend = cfg144.x;
    float maxBlend = cfg144.y;
    float varianceGamma = cfg144.z;
    float historyWeightScale = cfg144.w;

    LARP_PRECISE float reactiveBlendConf = mad(mad(-reactiveDecay, confidence, min(minBlend, blendConf)), reactiveFloat, blendConf);

    LARP_PRECISE float2 activeVelRef = product2(srcRect.zw, product2(float2(2560.0f, 1440.0f), activeVel));
    LARP_PRECISE float activeSpeed = max(asfloat(0x358637bdu), sqrt(mad(activeVelRef.x, activeVelRef.x, activeVelRef.y * activeVelRef.y)));
    LARP_PRECISE float depthAtten = saturate(product(asfloat(0x3d888889u), -linearZ) + 1.0f);
    gamma = mad(product(saturate(product(asfloat(0x3c23d70au), activeSpeed)), 0.25f - gamma), depthAtten, gamma);

    // Ellipsoidal variance clipping in YCoCg.
    LARP_PRECISE float3 clipExtent = mad(product3(varianceGamma.xxx, sigma), gamma.xxx, asfloat(0x322bcc77u));
    LARP_PRECISE float3 offset = float3(
        mad(hY, hInvTone, -mean.x),
        mad(hCo, hInvTone, -mean.y),
        mad(hCg, hInvTone, -mean.z)
    );
#ifdef LARP_FAST_REPLACE
    float3 normOff = product3(abs(offset), abs(rcp(clipExtent)));
#else
    LARP_PRECISE float3 normOff = product3(abs(offset), abs(1.0f / clipExtent));
#endif
    float maxUnit = max(max(normOff.x, normOff.y), normOff.z);
    LARP_PRECISE float3 clippedHist = histYCoCg;
    if (1.0f < maxUnit)
    {
#ifdef LARP_FAST_REPLACE
        float invMax = rcp(maxUnit);
#else
        LARP_PRECISE float invMax = 1.0f / maxUnit;
#endif
        clippedHist = mad(offset, invMax.xxx, mean);
    }

    // Per-wave anti-flicker detection on 3x3 perceptual Lab lightness.
    LARP_PRECISE float2 centerPrevUV = mad(srcRect.zw, centerVel, uv);
    LARP_PRECISE float2 centerVelRef = product2(srcRect.zw, product2(float2(2560.0f, 1440.0f), centerVel));
    LARP_PRECISE float centerSpeedSat = saturate(max(asfloat(0x358637bdu), sqrt(mad(centerVelRef.x, centerVelRef.x, centerVelRef.y * centerVelRef.y))));
    float resetMax = max(0.0f, float(resetFlag));
    bool centerDepthZero = (0.0f == d[4]);

    bool waveSlow = WaveActiveAnyTrue(!(1.0f <= centerSpeedSat));
    bool skipFlicker = true;
    if (waveSlow)
        skipFlicker = !WaveActiveAnyTrue(!centerDepthZero);

    float flickerOut = 0.0f;
    float flickerMaskOut = 0.0f;
    float effectiveReset = resetMax;
    float flickerTrigger = 0.0f;
    if ((flickerEnable != 0u) && !skipFlicker)
    {
        Texture2D<float4> flickerHistTex = ResourceDescriptorHeap[slot(entry(passTable, 96u))];
        float prevFlicker = flickerHistTex.SampleLevel(linearClamp, centerPrevUV, 0.0f).x;

        float labMin = min(3.402823466e38f, lab[0]);
        float labMax = max(-3.402823466e38f, lab[0]);
        LARP_PRECISE float labSum = lab[0];
        LARP_PRECISE float labSum2 = lab[0] * lab[0];
        [unroll] for (uint k = 1u; k < 9u; ++k)
        {
            labMin = min(labMin, lab[k]);
            labMax = max(labMax, lab[k]);
            labSum += lab[k];
            labSum2 = mad(lab[k], lab[k], labSum2);
        }
#ifdef LARP_FAST_REPLACE
        float invLabRange = rcp(labMax - labMin);
#else
        LARP_PRECISE float invLabRange = 1.0f / (labMax - labMin);
#endif
        uint patternBits = 16u;
        [unroll] for (uint k = 0u; k < 9u; ++k)
        {
            if (k == 4u)
                continue;
            LARP_PRECISE float relDiff = product(abs(lab[k] - lab[4]), invLabRange);
            if (!(0.75f < relDiff))
                patternBits |= (1u << k);
        }

        LARP_PRECISE float labMean = product(oneNinth, labSum);
        LARP_PRECISE float labStd = sqrt(abs(mad(oneNinth, labSum2, -(labMean * labMean))));
        bool isolated = !isReactive
            && (patternBits != 16u)
            && ((patternBits & 54u) != 54u)
            && ((patternBits & 27u) != 27u)
            && ((patternBits & 216u) != 216u)
            && ((patternBits & 432u) != 432u)
            && ((patternBits & 495u) != 495u);
        float isoF = isolated ? 1.0f : 0.0f;
        LARP_PRECISE float flickerNew = saturate(saturate(3.0f * labStd) * isoF);
        float histBlend = min(max(reactiveBlendConf, 0.0f), asfloat(0x3f733333u));
        LARP_PRECISE float flickerAccum = mad(histBlend, prevFlicker - flickerNew, flickerNew);

        bool camNonZero = any(abs(camPos) > 0.0f);
        float skyReset = (centerDepthZero && camNonZero) ? 1.0f : 0.0f;
        float disoccFlag = (0.0f < disoccWeight) ? 1.0f : 0.0f;
        float reactiveRFlag = (0.0f < reactiveSample.x) ? 1.0f : 0.0f;
        float suppress = max(max(max(asfloat(0x3dcccccd) * isoF, saturate(product(10.0f, reactiveSample.z))), disoccFlag),
                             max(max(centerSpeedSat, skyReset), reactiveRFlag));
        LARP_PRECISE float flickerMask = product(1.0f - suppress, asfloat(0x3eaaaaabu) + histRaw.w);
        flickerMaskOut = flickerMask;
        flickerOut = product(saturate(max(flickerMask, flickerMask)), flickerAccum);
        if (asfloat(0x3dcccccd) < flickerOut)
        {
            flickerTrigger = 1.0f;
            effectiveReset = max(resetMax, 1.0f);
        }
    }

    // Temporal blend between current filtered sample and clipped history.
    LARP_PRECISE float3 resolvedYCoCg = mean;
    bool inBounds = (0.0f <= prevUV.x) && (0.0f <= prevUV.y) && (1.0f >= prevUV.x) && (1.0f >= prevUV.y);
    if (inBounds)
    {
        LARP_PRECISE float depthWeight = saturate(product(asfloat(0x43f9ffffu), -chosenDepth) + 1.0f);
        LARP_PRECISE float speedWeight = saturate(product(10.0f, -activeSpeed) + 1.0f);
        LARP_PRECISE float dynMinBlend = mad(product(speedWeight, depthWeight), maxBlend - minBlend, minBlend);
        LARP_PRECISE float histWeight = product(historyWeightScale, reactiveBlendConf);
        LARP_PRECISE float blendCap = mad(mad(asfloat(0x3f7ae148u), histWeight, -dynMinBlend), flickerTrigger, dynMinBlend);
        LARP_PRECISE float alpha = median3(histWeight, 0.0f, blendCap);

        LARP_PRECISE float unclipBlend = product(product(effectiveReset, reactiveBlendConf), saturate(reprojSpeed * -2.0f + 1.0f));
        LARP_PRECISE float3 targetHist = mad(unclipBlend.xxx, histYCoCg - clippedHist, clippedHist);
        LARP_PRECISE float3 currentColor = mad(histWeight.xxx, clampedFilt - mean, mean);
        resolvedYCoCg = mad(alpha.xxx, targetHist - currentColor, currentColor);
    }

    // Inverse tone map and YCoCg -> RGB.
#ifdef LARP_FAST_REPLACE
    float invOutTone = rcp(mad(-resolvedYCoCg.x, toneScale, 1.0f));
#else
    LARP_PRECISE float invOutTone = 1.0f / mad(-resolvedYCoCg.x, toneScale, 1.0f);
#endif
    LARP_PRECISE float outG = product(invOutTone, resolvedYCoCg.z + resolvedYCoCg.x);
    LARP_PRECISE float outR = product(invOutTone, (resolvedYCoCg.x + resolvedYCoCg.y) - resolvedYCoCg.z);
    LARP_PRECISE float outB = product(invOutTone, (resolvedYCoCg.x - resolvedYCoCg.y) - resolvedYCoCg.z);
    LARP_PRECISE float3 outRGB = product3(invExposureMul.xxx, float3(outR, outG, outB));

    // Optional temporal reprojection of two auxiliary mask buffers.
    uint4 cfg64 = cfgBuf.Load4(cfgBase + 64u);
    LARP_PRECISE float4 mask0Out = 0.0f.xxxx;
    LARP_PRECISE float2 mask1Out = 0.0f.xx;
    if (cfg64.z != 0u)
    {
        Texture2D<uint4> maskFlagsTex = ResourceDescriptorHeap[slot(entry(passTable, 32u))];
        uint maskFlag = maskFlagsTex.Load(int3(srcCoordTrunc, 0)).y;
        bool useCurrentUV = ((maskFlag >> 7u) & 1u) == 1u;
        float2 maskUV = useCurrentUV ? uv : prevUV;
        int2 maskCoord = int2(product2(srcRect.xy, maskUV));

        Texture2D<uint4> mask0RawTex = ResourceDescriptorHeap[slot(entry(passTable, 64u))];
        uint packed0 = mask0RawTex.Load(int3(maskCoord, 0)).x;
        float4 m0;
        if (int(cfg64.w) < 0)
            m0 = saturate(float4(packed0 & 15u, (packed0 >> 4u) & 15u, (packed0 >> 8u) & 15u, (packed0 >> 12u) & 15u) * asfloat(0x3d888889u));
        else
            m0 = saturate(float(packed0 & 255u) * asfloat(0x3b808081u)).xxxx;

        if (resetFlag == 0u)
        {
            Texture2D<float4> mask0HistTex = ResourceDescriptorHeap[slot(entry(passTable, 384u))];
            float4 c0 = mask0HistTex.SampleLevel(pointClamp, uv, 0.0f);
            float4 c1 = mask0HistTex.SampleLevel(pointClamp, float2(uv.x, uv.y - srcRect.w), 0.0f);
            float4 c2 = mask0HistTex.SampleLevel(pointClamp, float2(uv.x - srcRect.z, uv.y), 0.0f);
            float4 c3 = mask0HistTex.SampleLevel(pointClamp, float2(uv.x + srcRect.z, uv.y), 0.0f);
            float4 c4 = mask0HistTex.SampleLevel(pointClamp, float2(uv.x, uv.y + srcRect.w), 0.0f);
            float4 m0Min = min(min(min(min(c0, c1), c2), c3), c4);
            float4 m0Max = max(max(max(max(c0, c1), c2), c3), c4);
            float4 m0Clip = float4(
                median3(m0.x, m0Min.x, m0Max.x),
                median3(m0.y, m0Min.y, m0Max.y),
                median3(m0.z, m0Min.z, m0Max.z),
                median3(m0.w, m0Min.w, m0Max.w)
            );
            mask0Out = mad(asfloat(cfg80.y).xxxx, m0Clip - c0, c0);
        }
        else
        {
            mask0Out = m0;
        }

        Texture2D<uint4> mask1RawTex = ResourceDescriptorHeap[slot(entry(passTable, 256u))];
        uint packed1 = mask1RawTex.Load(int3(maskCoord, 0)).x;
        float2 m1;
        if (int(cfg80.x) < 0)
            m1 = saturate(float2(packed1 & 15u, (packed1 >> 4u) & 15u) * asfloat(0x3d888889u));
        else
            m1 = saturate(float(packed1 & 255u) * asfloat(0x3b808081u)).xx;

        if (resetFlag == 0u)
        {
            Texture2D<float4> mask1HistTex = ResourceDescriptorHeap[slot(entry(passTable, 192u))];
            float2 c0 = mask1HistTex.SampleLevel(pointClamp, uv, 0.0f).xy;
            float2 c1 = mask1HistTex.SampleLevel(pointClamp, float2(uv.x, uv.y - srcRect.w), 0.0f).xy;
            float2 c2 = mask1HistTex.SampleLevel(pointClamp, float2(uv.x - srcRect.z, uv.y), 0.0f).xy;
            float2 c3 = mask1HistTex.SampleLevel(pointClamp, float2(uv.x + srcRect.z, uv.y), 0.0f).xy;
            float2 c4 = mask1HistTex.SampleLevel(pointClamp, float2(uv.x, uv.y + srcRect.w), 0.0f).xy;
            float2 m1Min = min(min(min(min(c0, c1), c2), c3), c4);
            float2 m1Max = max(max(max(max(c0, c1), c2), c3), c4);
            float2 m1Clip = float2(median3(m1.x, m1Min.x, m1Max.x), median3(m1.y, m1Min.y, m1Max.y));
            mask1Out = mad(asfloat(cfg80.z).xx, m1Clip - c0, c0);
        }
        else
        {
            mask1Out = m1;
        }
    }

    RWTexture2D<float4> resolvedOut = ResourceDescriptorHeap[slot(entry(passTable, 640u))];
    resolvedOut[pixel] = float4(outRGB, filtered.w);

    if (flickerEnable != 0u)
    {
        RWTexture2D<float4> flickerTexOut = ResourceDescriptorHeap[slot(entry(passTable, 576u))];
        flickerTexOut[pixel] = flickerOut.xxxx;
    }

    if (encodeRgb9e5Flag != 0u)
    {
        float3 clamped = min(max(outRGB, 0.0f), 65408.0f);
        float maxCh = max(max(max(asfloat(0x37800000u), clamped.r), clamped.g), clamped.b);
        uint expBits = (asuint(maxCh) + 125845504u) & 2139095040u;
        float biasF = asfloat(expBits);
        LARP_PRECISE float3 biasedRgb = biasF + clamped;
        uint rBits = asuint(biasedRgb.r);
        uint gBits = asuint(biasedRgb.g);
        uint bBits = asuint(biasedRgb.b);
        uint packed = ((expBits << 4u) + 268435456u) | (bBits << 18u) | (gBits << 9u) | (rBits & 511u);
        RWTexture2D<float4> rgb9e5Out = ResourceDescriptorHeap[slot(entry(passTable, 608u))];
        rgb9e5Out[pixel] = asfloat(packed).xxxx;
    }
    else
    {
        RWTexture2D<float4> historyOut = ResourceDescriptorHeap[slot(entry(passTable, 544u))];
        historyOut[pixel] = float4(outRGB, flickerMaskOut);
    }

    RWTexture2D<float4> mask0TexOut = ResourceDescriptorHeap[slot(entry(passTable, 480u))];
    mask0TexOut[pixel] = mask0Out;
    RWTexture2D<float4> mask1TexOut = ResourceDescriptorHeap[slot(entry(passTable, 512u))];
    mask1TexOut[pixel] = float4(mask1Out.x, mask1Out.y, mask1Out.x, mask1Out.x);
}
