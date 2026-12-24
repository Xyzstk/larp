// This file is part of the FidelityFX SDK.
//
// Copyright (C) 2026 Advanced Micro Devices, Inc.
// 
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files(the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and /or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions :
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
// THE SOFTWARE.

#ifndef FFX_FRAMEINTERPOLATION_H
#define FFX_FRAMEINTERPOLATION_H

struct InterpolationSourceColor
{
    FfxFloat32x3 fRaw;
    FfxFloat32x3 fLinear;
    FfxFloat32   fBilinearWeightSum;
};

InterpolationSourceColor NewInterpolationSourceColor()
{
    InterpolationSourceColor c;
    c.fRaw = FfxFloat32x3(0.0, 0.0, 0.0);
    c.fLinear = FfxFloat32x3(0.0, 0.0, 0.0);
    c.fBilinearWeightSum = 0.0;
    return c;
}

InterpolationSourceColor SampleTextureBilinear(FfxBoolean isCurrent, FfxFloat32x2 fUv, FfxFloat32x2 fMotionVector, FfxInt32x2 texSize)
{
    InterpolationSourceColor result = NewInterpolationSourceColor();

    FfxFloat32x2 fReprojectedUv = fUv + fMotionVector;
    BilinearSamplingData bilinearInfo = GetBilinearSamplingData(fReprojectedUv, texSize);

    FfxFloat32x3 fColor = FfxFloat32x3(0.0, 0.0, 0.0);
    FfxFloat32 fWeightSum = 0.0f;
    for (FfxInt32 iSampleIndex = 0; iSampleIndex < 4; iSampleIndex++) {

        const FfxInt32x2 iOffset = bilinearInfo.iOffsets[iSampleIndex];
        const FfxInt32x2 iSamplePos = bilinearInfo.iBasePos + iOffset;

        if (IsInRect(iSamplePos, ColorRectBase(), ColorRectSize()))
        {
            FfxFloat32 fWeight = bilinearInfo.fWeights[iSampleIndex];

            if (isCurrent)
                fColor += LoadCurrentBackbuffer(iSamplePos).rgb * fWeight;
            else
                fColor += LoadPreviousBackbuffer(iSamplePos).rgb * fWeight;
            fWeightSum += fWeight;
        }
    }

    //normalize colors
    fColor = (fWeightSum != 0.0f) ? fColor / fWeightSum : FfxFloat32x3(0.0f, 0.0f, 0.0f);

    result.fRaw               = fColor;
    result.fLinear            = RawRGBToLinear(fColor);
    result.fBilinearWeightSum = fWeightSum;

    return result;
}

void updateInPaintingWeight(inout FfxFloat32 fInPaintingWeight, FfxFloat32 fFactor)
{
    fInPaintingWeight = ffxSaturate(ffxMax(fInPaintingWeight, fFactor));
}

FfxFloat32 ComputeGenerationEdgeFade(FfxFloat32x2 fRectMarginPx, FfxFloat32x2 fOffsetPx)
{
#if defined(LARP_NO_EDGE_FADE) && LARP_NO_EDGE_FADE
    // LARP: built without the fade (LARP_FG_EDGE_FIX off): AMD's pass as it was.
    return 0.0f;
#endif
    // The nearer of the two opposite warps is |offset| closer to either edge.
    // The feather is twice the displacement, at most 128 display pixels: the real
    // frame and the generated one are apart by the motion, and a short ramp
    // between them shows as a translucent line at speed (LARP). Nearly still,
    // it is as narrow, so a static border is unchanged.
    const FfxFloat32x2 fMotionPx = abs(fOffsetPx);
    const FfxFloat32x2 fWarpMarginPx = fRectMarginPx - fMotionPx;
    const FfxFloat32x2 fFeatherPx = clamp(2.0f * fMotionPx, ffxBroadcast2(FFX_FRAMEINTERPOLATION_EPSILON), ffxBroadcast2(128.0f));
    const FfxFloat32x2 fFade = 1.0f - smoothstep(ffxBroadcast2(0.0f), fFeatherPx, fWarpMarginPx);
    return ffxMax(fFade.x, fFade.y);
}

// LARP: the player's car (crates/larp-gpu/src/fgcar). Our disocclusion pass
// writes each channel as n / 255, n = 16 * validity (0 to 15) + the shadow
// zone's weight (1 to 14; 0 or 15 none): validity eases from both frames to one
// next to the car, and the zone marks where the car's shadow can fall. Read
// tap by tap over AMD's bilinear footprint, the least validity of the taps
// (AMD's sample and test for 1: valid only where every texel is), and the most
// zone weight. AMD's own 0 and 1 read as AMD reads them. The first texel
// carries the zoom instead (LarpZoom), and reads as valid, with no zone.
FfxFloat32x2 LarpDisocclusionFactor(FfxFloat32x2 fLrUv, out FfxFloat32 fShadowZone)
{
    const BilinearSamplingData data = GetBilinearSamplingData(fLrUv, GetMaxRenderSize());
    const FfxInt32x2 iLast = GetMaxRenderSize() - FfxInt32x2(1, 1);
    FfxFloat32x2 fFactor = FfxFloat32x2(1.0f, 1.0f);
    fShadowZone = 0.0f;
    FFX_UNROLL
    for (FfxInt32 i = 0; i < 4; ++i)
    {
        const FfxInt32x2 iTap = clamp(data.iBasePos + data.iOffsets[i], FfxInt32x2(0, 0), iLast);
        if (data.fWeights[i] > 0.0f && any(iTap != FfxInt32x2(0, 0)))
        {
            const FfxUInt32x2 n = FfxUInt32x2(round(ffxSaturate(LoadDisocclusionMask(iTap).xy) * 255.0f));
            fFactor = ffxMin(fFactor, FfxFloat32x2(n >> 4) / 15.0f);
            // Both channels carry the same zone.
            const FfxUInt32 iZone = n.x & 15u;
            if (iZone != 0u && iZone != 15u)
            {
                fShadowZone = ffxMax(fShadowZone, FfxFloat32(iZone) / 14.0f);
            }
        }
    }
    return fFactor;
}

// LARP: the zoom from the previous real frame to the current one (the
// camera's field of view changing as the car speeds up or brakes): what is
// still against the camera, the car and its shadow, sits (zoom) times as far
// from the screen's middle in the current frame as in the previous. From our
// disocclusion pass's first texel, 16 bits for 1 - 0.1 to 1 + 0.1; 1 when
// none is known (AMD's 0 or 1 there).
static const FfxFloat32 LarpZoomRange = 0.1f;

FfxFloat32 LarpZoom()
{
    const FfxUInt32x2 n = FfxUInt32x2(round(ffxSaturate(LoadDisocclusionMask(FfxInt32x2(0, 0)).xy) * 255.0f));
    const FfxUInt32 iCode = (n.x << 8) | n.y;
    if (iCode == 0u || iCode == 0xffffu)
    {
        return 1.0f;
    }
    return 1.0f + (FfxFloat32(iCode) - 32768.0f) * (LarpZoomRange / 32768.0f);
}

// LARP: the car's shadow stays with the car on screen while the road it falls
// on moves, so the two real frames' samples along the road's vector land on
// either side of the shadow's edge, and blended they draw the edge twice.
// Where the two samples disagree, this pixel leans toward the real frames
// where this spot of the shadow is in each (with the zoom, half of it either
// way, from the screen's middle): by how far apart the samples are (a share of
// the brighter, from Agree to Apart), and by fZone, which fades out toward the
// zone's edge. Road the two frames agree on is left moving as it is.
static const FfxFloat32 LarpShadowAgree = 0.08f;
static const FfxFloat32 LarpShadowApart = 0.3f;
static const FfxFloat32x3 LarpLuma = FfxFloat32x3(0.2126f, 0.7152f, 0.0722f);

FfxFloat32 LarpDisagreement(FfxFloat32x3 a, FfxFloat32x3 b)
{
    const FfxFloat32 la = dot(a, LarpLuma);
    const FfxFloat32 lb = dot(b, LarpLuma);
    const FfxFloat32 fShare = abs(la - lb) / ffxMax(ffxMax(la, lb), 1e-4f);
    return ffxSaturate((fShare - LarpShadowAgree) / (LarpShadowApart - LarpShadowAgree));
}

// This spot of the shadow in each real frame (previous, current), in screen
// UV, as an offset from fUv for SampleTextureBilinear.
void LarpShadowOffsets(FfxUInt32x2 iPxPos, out FfxFloat32x2 fToPrevious, out FfxFloat32x2 fToCurrent)
{
    const FfxFloat32 fHalf = sqrt(LarpZoom());
    const FfxFloat32x2 fMiddle = FfxFloat32x2(ColorRectBase()) + 0.5f * FfxFloat32x2(ColorRectSize());
    const FfxFloat32x2 fFromMiddle = FfxFloat32x2(iPxPos) + 0.5f - fMiddle;
    fToPrevious = fFromMiddle * (1.0f / fHalf - 1.0f) / FfxFloat32x2(DisplaySize());
    fToCurrent  = fFromMiddle * (fHalf - 1.0f) / FfxFloat32x2(DisplaySize());
}

// Both real frames' samples valid: toward both frames at this spot.
void LarpShadowSide(FfxFloat32x3 fHerePrev, FfxFloat32x3 fHereCurr, FfxFloat32x3 fPrev, FfxFloat32x3 fCurr, FfxFloat32 fZone, inout FfxFloat32x3 fInterpolatedColor)
{
    fInterpolatedColor = ffxLerp(fInterpolatedColor, 0.5f * (fHerePrev + fHereCurr), LarpDisagreement(fPrev, fCurr) * fZone);
}

// One valid (the car hid the road in the other frame): toward that frame at
// this spot, where its sample disagrees with it.
void LarpShadowOneSide(FfxFloat32x3 fHere, FfxFloat32x3 fSample, FfxFloat32 fZone, inout FfxFloat32x3 fInterpolatedColor)
{
    fInterpolatedColor = ffxLerp(fInterpolatedColor, fHere, LarpDisagreement(fSample, fHere) * fZone);
}void computeInterpolatedColor(FfxUInt32x2 iPxPos, out FfxFloat32x3 fInterpolatedColor, inout FfxFloat32 fInPaintingWeight)
{
    const FfxFloat32x2 fUvInUpscalerOutputSpace = (FfxFloat32x2(iPxPos - ColorRectBase()) + 0.5f) / ColorRectSize();
    const FfxFloat32x2 fUvInScreenSpace       = (FfxFloat32x2(iPxPos) + 0.5f) / DisplaySize();
    const FfxFloat32x2 fLrUvInUpscalerOutputSpace = fUvInUpscalerOutputSpace * (FfxFloat32x2(RenderSize()) / GetMaxRenderSize());

    const FfxFloat32x2 fUvLetterBoxScale = FfxFloat32x2(ColorRectSize()) / DisplaySize();

    // Result in wrong pixel coordinate get motion vector. 
    // game MV are top left aligned, the function scales them to render res UV
    VectorFieldEntry gameMv;
    LoadInpaintedGameFieldMv(fUvInUpscalerOutputSpace, gameMv);

    // LARP: the disocclusion factor (eased next to the car) and the car's shadow
    // zone; next to the car, the road's own vector where AMD's field has a hole.
    FfxFloat32 fLarpShadowZone;
    FfxFloat32x2 fDisocclusionFactor = LarpDisocclusionFactor(fLrUvInUpscalerOutputSpace, fLarpShadowZone);
    if (fLarpShadowZone > 0.0f)
    {
        LarpFillGameMvBelow(fUvInUpscalerOutputSpace, gameMv);
    }

    // OF is done on the back buffers which already have black bars
    VectorFieldEntry ofMv;
    SampleOpticalFlowMotionVectorField(fUvInScreenSpace, ofMv);

    const FfxFloat32x2 fPxCenter = FfxFloat32x2(iPxPos) + 0.5f;
    const FfxFloat32x2 fRectMin = FfxFloat32x2(InterpolationRectBase());
    const FfxFloat32x2 fRectMax = fRectMin + InterpolationRectSize();
    const FfxFloat32x2 fRectMarginPx = ffxMin(fPxCenter - fRectMin, fRectMax - fPxCenter);
    const FfxFloat32 fEdgeFade = ComputeGenerationEdgeFade(fRectMarginPx, gameMv.fMotionVector * ColorRectSize());
    if (fEdgeFade >= 1.0f)
    {
        fInterpolatedColor = LoadCurrentBackbuffer(iPxPos).rgb;
        fInPaintingWeight = 0.0f;
        return;
    }


    InterpolationSourceColor fPrevColorGame = SampleTextureBilinear(false, fUvInScreenSpace, +gameMv.fMotionVector * fUvLetterBoxScale, DisplaySize()); // Get in previous frame buffer, the color of interpolated pixel
    InterpolationSourceColor fCurrColorGame = SampleTextureBilinear(true, fUvInScreenSpace, -gameMv.fMotionVector * fUvLetterBoxScale, DisplaySize()); // Get color in current framebuffer, of color of interpolated pixel

    InterpolationSourceColor fPrevColorOF = SampleTextureBilinear(false, fUvInScreenSpace, +ofMv.fMotionVector * fUvLetterBoxScale, DisplaySize());
    InterpolationSourceColor fCurrColorOF = SampleTextureBilinear(true, fUvInScreenSpace, -ofMv.fMotionVector * fUvLetterBoxScale, DisplaySize());

    FfxFloat32 fDisoccludedFactor = 0.0f;

    // Disocclusion logic
    {
        fDisocclusionFactor.x *= FfxFloat32(!gameMv.bPosOutside); // fDisocclusionFactor.x of 1 means the pos of interpolated pixel is within bounds of previous frame.
        fDisocclusionFactor.y *= FfxFloat32(!gameMv.bNegOutside); // fDisocclusionFactor.y of 1 means the pos of interpolated pixel is within bounds of current frame

        // Inpaint in bi-directional disocclusion areas
        updateInPaintingWeight(fInPaintingWeight, FfxFloat32(length(fDisocclusionFactor) <= FFX_FRAMEINTERPOLATION_EPSILON));

        FfxFloat32 t = 0.5f;
        t += 0.5f * (1 - (fDisocclusionFactor.x));
        t -= 0.5f * (1 - (fDisocclusionFactor.y));
        // Say if fDisocclusionFactor.x is 1 and fDisocclusionFactor.y = 0, then t will be 0. fInterpolatedColor will be entirely from fPrevColorGame 
        fInterpolatedColor = ffxLerp(fPrevColorGame.fRaw, fCurrColorGame.fRaw, ffxSaturate(t));
        fDisoccludedFactor = ffxSaturate(1 - ffxMin(fDisocclusionFactor.x, fDisocclusionFactor.y));

        if (fPrevColorGame.fBilinearWeightSum == 0.0f)
        {
            fInterpolatedColor = fCurrColorGame.fRaw;
        }
        else if (fCurrColorGame.fBilinearWeightSum == 0.0f)
        {
            fInterpolatedColor = fPrevColorGame.fRaw;
        }
        if (fPrevColorGame.fBilinearWeightSum == 0 && fCurrColorGame.fBilinearWeightSum == 0)
        {
            fInPaintingWeight = 1.0f;
        }
    }

    {

        FfxFloat32 ofT = 0.5f;

        if (fPrevColorOF.fBilinearWeightSum > 0 && fCurrColorOF.fBilinearWeightSum > 0)
        {
            ofT = 0.5f;
        }
        else if (fPrevColorOF.fBilinearWeightSum > 0)
        {
            ofT = 0;
        } else {
            ofT = 1;
        }

        FfxFloat32x3 ofColor = ffxLerp(fPrevColorOF.fRaw, fCurrColorOF.fRaw, ofT);

        FfxFloat32 fOF_Sim = NormalizedDot3(fPrevColorOF.fRaw, fCurrColorOF.fRaw);
        FfxFloat32 fGame_Sim = NormalizedDot3(fPrevColorGame.fRaw, fCurrColorGame.fRaw);

        fGame_Sim = ffxLerp(ffxMax(FFX_FRAMEINTERPOLATION_EPSILON, fGame_Sim), 1.0f, ffxSaturate(fDisoccludedFactor));
        FfxFloat32 fGameMvBias = ffxPow(ffxSaturate(fGame_Sim / ffxMax(FFX_FRAMEINTERPOLATION_EPSILON, fOF_Sim)), 1.0f);

        const FfxFloat32 fFrameIndexFactor = FfxFloat32(FrameIndexSinceLastReset() < 10);
        fGameMvBias = ffxLerp(fGameMvBias, 1.0f, fFrameIndexFactor);

        fGameMvBias = ffxSaturate(fGameMvBias);
        const FfxFloat32 fOFEdgeFade = fGameMvBias < 1.0f
            ? ComputeGenerationEdgeFade(fRectMarginPx, ofMv.fMotionVector * ColorRectSize())
            : 0.0f;
        if (fEdgeFade > 0.0f || fOFEdgeFade > 0.0f)
        {
            const FfxFloat32x3 fCurrentColor = LoadCurrentBackbuffer(iPxPos).rgb;
            ofColor = ffxLerp(ofColor, fCurrentColor, fOFEdgeFade);
            fInterpolatedColor = ffxLerp(ofColor, fInterpolatedColor, fGameMvBias);
            if (fEdgeFade > 0.0f)
            {
                // Preserve the current-color share when a later pass applies inpainting.
                fInPaintingWeight *= 1.0f - fEdgeFade;
                fInterpolatedColor = ffxLerp(fInterpolatedColor, fCurrentColor, fEdgeFade / (1.0f - fInPaintingWeight));
            }
        }
        else
        {
            fInterpolatedColor = ffxLerp(ofColor, fInterpolatedColor, fGameMvBias);
        }
    }

    // LARP: next to the player's car, away from the screen's edge: with a
    // sample of each real frame along the game's vector, the one on this
    // pixel's side of the shadow; with one (the car hid the other), this
    // pixel's own where the sample is off the shadow's side.
    if (fLarpShadowZone > 0.0f && fEdgeFade <= 0.0f)
    {
        // Validity eases next to the car: each frame counts by its share, and
        // the cases blend by those shares, so no line falls where a share
        // crosses a step.
        const FfxFloat32 fPrev = fPrevColorGame.fBilinearWeightSum > 0.0f ? ffxSaturate(fDisocclusionFactor.x) : 0.0f;
        const FfxFloat32 fCurr = fCurrColorGame.fBilinearWeightSum > 0.0f ? ffxSaturate(fDisocclusionFactor.y) : 0.0f;
        const FfxFloat32x3 fAsIs = fInterpolatedColor;
        FfxFloat32x2 fToPrevious;
        FfxFloat32x2 fToCurrent;
        LarpShadowOffsets(iPxPos, fToPrevious, fToCurrent);
        const InterpolationSourceColor fHerePrev = SampleTextureBilinear(false, fUvInScreenSpace, fToPrevious, DisplaySize());
        const InterpolationSourceColor fHereCurr = SampleTextureBilinear(true, fUvInScreenSpace, fToCurrent, DisplaySize());
        FfxFloat32x3 fBoth = fAsIs;
        FfxFloat32x3 fPrevOnly = fAsIs;
        FfxFloat32x3 fCurrOnly = fAsIs;
        if (fPrev * fCurr > 0.0f && fHerePrev.fBilinearWeightSum > 0.0f && fHereCurr.fBilinearWeightSum > 0.0f)
        {
            LarpShadowSide(fHerePrev.fRaw, fHereCurr.fRaw, fPrevColorGame.fRaw, fCurrColorGame.fRaw, fLarpShadowZone, fBoth);
        }
        if (fPrev * (1.0f - fCurr) > 0.0f && fHerePrev.fBilinearWeightSum > 0.0f)
        {
            LarpShadowOneSide(fHerePrev.fRaw, fPrevColorGame.fRaw, fLarpShadowZone, fPrevOnly);
        }
        if (fCurr * (1.0f - fPrev) > 0.0f && fHereCurr.fBilinearWeightSum > 0.0f)
        {
            LarpShadowOneSide(fHereCurr.fRaw, fCurrColorGame.fRaw, fLarpShadowZone, fCurrOnly);
        }
        fInterpolatedColor = fBoth * (fPrev * fCurr) + fPrevOnly * (fPrev * (1.0f - fCurr))
            + fCurrOnly * (fCurr * (1.0f - fPrev)) + fAsIs * ((1.0f - fPrev) * (1.0f - fCurr));
    }
}

void computeFrameinterpolation(FfxInt32x2 iPxPos)
{
    FfxFloat32x3 fColor            = FfxFloat32x3(0, 0, 0);
    FfxFloat32   fInPaintingWeight = 0.0f;

    if (IsInRect(iPxPos, InterpolationRectBase(), InterpolationRectSize()) == false)
    {
        // outside this rect copy from current backbuffer
        fColor = LoadCurrentBackbuffer(iPxPos);
    }
    else if (FrameIndexSinceLastReset() == 0)
    {
        // if we just reset copy the current back buffer and don't interpolate
        fColor = LoadCurrentBackbuffer(iPxPos);
    }
    else
    {
        computeInterpolatedColor(iPxPos, fColor, fInPaintingWeight);
    }

    StoreFrameinterpolationOutput(FfxInt32x2(iPxPos), FfxFloat32x4(fColor, fInPaintingWeight));
}

#endif  // FFX_FRAMEINTERPOLATION_H
