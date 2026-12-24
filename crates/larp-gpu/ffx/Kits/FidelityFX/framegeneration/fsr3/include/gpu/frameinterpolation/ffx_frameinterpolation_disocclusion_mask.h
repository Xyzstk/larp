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

#ifndef FFX_FRAMEINTERPOLATION_DISOCCLUSION_MASK_H
#define FFX_FRAMEINTERPOLATION_DISOCCLUSION_MASK_H

FFX_STATIC const FfxFloat32 DepthClipBaseScale = 1.0f;

FfxFloat32 ComputeSampleDepthClip(FfxInt32x2 iPxSamplePos, FfxFloat32 fPreviousDepth, FfxFloat32 fPreviousDepthBilinearWeight, FfxFloat32 fCurrentDepthViewSpace)
{
    FfxFloat32 fPrevNearestDepthViewSpace = ConvertFromDeviceDepthToViewSpace(fPreviousDepth);

    // Depth separation logic ref: See "Minimum Triangle Separation for Correct Z-Buffer Occlusion"
    // Intention: worst case of formula in Figure4 combined with Ksep factor in Section 4
    const FfxFloat32 fHalfViewportWidth = RenderSize().x * 0.5f;
    FfxFloat32       fDepthThreshold    = ffxMax(fCurrentDepthViewSpace, fPrevNearestDepthViewSpace);

    // WARNING: Ksep only works with reversed-z with infinite projection.
    const FfxFloat32 Ksep                     = 1.37e-05f;
    FfxFloat32       fRequiredDepthSeparation = Ksep * fDepthThreshold * TanHalfFoV() * fHalfViewportWidth;
    FfxFloat32       fDepthDiff               = fCurrentDepthViewSpace - fPrevNearestDepthViewSpace;

    FfxFloat32 fDepthClipFactor = (fDepthDiff > 0) ? ffxSaturate(fRequiredDepthSeparation / fDepthDiff) : 1.0f;

    return fPreviousDepthBilinearWeight * fDepthClipFactor * ffxLerp(1.0f, DepthClipBaseScale, ffxSaturate(fDepthDiff * fDepthDiff));
}

FfxFloat32 LoadEstimatedDepth(FfxUInt32 estimatedIndex, FfxInt32x2 iSamplePos)
{
    const FfxFloat32x2 fUv = FfxFloat32x2(iSamplePos + 0.5f) / RenderSize();
    const FfxFloat32x2 fDistortionFieldUv = SampleDistortionField(fUv);
    FfxInt32x2 iDistortionPixelOffset = FfxInt32x2(fDistortionFieldUv.xy * RenderSize());

    if (estimatedIndex == 0)
    {
        return LoadReconstructedDepthPreviousFrame(iSamplePos + iDistortionPixelOffset);
    }
    else if (estimatedIndex == 1)
    {
        return LoadDilatedDepth(iSamplePos + iDistortionPixelOffset);
    }

    return 0;
}

FfxFloat32 ComputeDepthClip(FfxUInt32 estimatedIndex, FfxFloat32x2 fUvSample, FfxFloat32 fCurrentDepthSample)
{
    FfxFloat32 fCurrentDepthViewSpace = ConvertFromDeviceDepthToViewSpace(fCurrentDepthSample);
    BilinearSamplingData bilinearInfo = GetBilinearSamplingData(fUvSample, RenderSize());

    FfxFloat32 fDilatedSum = 0.0f;
    FfxFloat32 fDepth = 0.0f;
    FfxFloat32 fWeightSum = 0.0f;
    for (FfxInt32 iSampleIndex = 0; iSampleIndex < 4; iSampleIndex++) {

        const FfxInt32x2 iOffset = bilinearInfo.iOffsets[iSampleIndex];
        const FfxInt32x2 iSamplePos = bilinearInfo.iBasePos + iOffset;

        if (IsOnScreen(iSamplePos, RenderSize())) {
            const FfxFloat32 fWeight = bilinearInfo.fWeights[iSampleIndex];
            if (fWeight > fReconstructedDepthBilinearWeightThreshold) {

                const FfxFloat32 fPrevDepthSample = LoadEstimatedDepth(estimatedIndex, iSamplePos);
                const FfxFloat32 fPrevNearestDepthViewSpace = ConvertFromDeviceDepthToViewSpace(fPrevDepthSample);

                const FfxFloat32 fDepthDiff = fCurrentDepthViewSpace - fPrevNearestDepthViewSpace;

                if (fDepthDiff > 0.0f) {

#if FFX_FRAMEINTERPOLATION_OPTION_INVERTED_DEPTH
                    const FfxFloat32 fPlaneDepth = ffxMin(fPrevDepthSample, fCurrentDepthSample);
#else
                    const FfxFloat32 fPlaneDepth = ffxMax(fPrevDepthSample, fCurrentDepthSample);
#endif

                    const FfxFloat32x3 fCenter = GetViewSpacePosition(FfxInt32x2(RenderSize() * 0.5f), RenderSize(), fPlaneDepth);
                    const FfxFloat32x3 fCorner = GetViewSpacePosition(FfxInt32x2(0, 0), RenderSize(), fPlaneDepth);

                    const FfxFloat32 fHalfViewportWidth = length(FfxFloat32x2(RenderSize()));
                    const FfxFloat32 fDepthThreshold = ffxMin(fCurrentDepthViewSpace, fPrevNearestDepthViewSpace);

                    const FfxFloat32 Ksep = 1.37e-05f;
                    const FfxFloat32 Kfov = length(fCorner) / length(fCenter);
                    const FfxFloat32 fRequiredDepthSeparation = Ksep * Kfov * fHalfViewportWidth * fDepthThreshold;

                    const FfxFloat32 fResolutionFactor = ffxSaturate(length(FfxFloat32x2(RenderSize())) / length(FfxFloat32x2(1920.0f, 1080.0f)));
                    const FfxFloat32 fPower = ffxLerp(1.0f, 3.0f, fResolutionFactor);

                    fDepth += FfxFloat32((fRequiredDepthSeparation / fDepthDiff) >= 1.0f) * fWeight;
                    fWeightSum += fWeight;
                }
            }
        }
    }

    return (fWeightSum > 0.0f) ? ffxSaturate(1.0f - fDepth / fWeightSum) : 0.0f;
}

#if defined(FFX_FRAMEINTERPOLATION_BIND_SRV_DISTORTION_FIELD)
// LARP: the player's car (crates/larp-gpu/src/fgcar). The distortion field
// carries two masks at render size, in levels of a pixel (field * max(width,
// height)), all under half a pixel so the passes that offset their lookups by
// the field move none. x is this frame's, y the previous frame's:
//   0.49            the car's body;
//   0.41 to 0.43    the strip under it, its weight 1 at the body to 0 at its
//                   bottom (the car, as much as its weight);
//   0.44 to 0.46    the same, x only, also the shadow's zone at full weight;
//   0.26 to 0.38    x only: next to the car, where its shadow can fall, the
//                   zone's weight, fading out toward its edge.
//   Row 0's first 16 pixels, x only: the zoom between the two real frames
//   (the camera's field of view changing), one bit each, highest first: 0 or
//   0.49. Read by LarpZoomCode, and no mark.
FfxFloat32 LarpFieldLevel(FfxFloat32 fField)
{
    return fField * FfxFloat32(ffxMax(RenderSize().x, RenderSize().y));
}

static const FfxInt32 LarpZoomBits = 16;

FfxBoolean LarpZoomPixel(FfxInt32x2 iPxPos)
{
    return iPxPos.y == 0 && iPxPos.x < LarpZoomBits;
}

// The field at a pixel, with the zoom's pixels read as no mark.
FfxFloat32x2 LarpLoadField(FfxInt32x2 iPxPos)
{
    return LarpZoomPixel(iPxPos) ? FfxFloat32x2(0.0f, 0.0f) : LoadDistortionField(iPxPos);
}

// The zoom's 16 bits, as written into row 0.
FfxUInt32 LarpZoomCode()
{
    FfxUInt32 iCode = 0u;
    for (FfxInt32 i = 0; i < LarpZoomBits; ++i)
    {
        iCode = (iCode << 1) | (LarpFieldLevel(LoadDistortionField(FfxInt32x2(i, 0)).x) > 0.25f ? 1u : 0u);
    }
    return iCode;
}

// How much of the car a field value is: 1 the body, 0 to 1 the strip.
FfxFloat32 LarpCarness(FfxFloat32 fField)
{
    const FfxFloat32 fLevel = LarpFieldLevel(fField);
    if (fLevel > 0.47f)
    {
        return 1.0f;
    }
    if (fLevel > 0.435f)
    {
        return ffxSaturate((fLevel - 0.44f) / 0.02f);
    }
    return fLevel > 0.4f ? ffxSaturate((fLevel - 0.41f) / 0.02f) : 0.0f;
}

// The shadow zone's weight at a pixel: 0 outside it.
FfxFloat32 LarpShadowZoneAt(FfxInt32x2 iPxPos)
{
    const FfxFloat32 fLevel = LarpFieldLevel(LarpLoadField(iPxPos).x);
    if (fLevel > 0.435f && fLevel < 0.47f)
    {
        return 1.0f;
    }
    return (fLevel > 0.25f && fLevel < 0.39f) ? ffxSaturate((fLevel - 0.26f) / 0.12f) : 0.0f;
}

// How much of the car the bilinear footprint at fUv touches (the most of its
// taps): iChannel 0 in the current frame, 1 in the previous one.
FfxFloat32 LarpCarAt(FfxFloat32x2 fUv, FfxUInt32 iChannel)
{
    const BilinearSamplingData data = GetBilinearSamplingData(fUv, RenderSize());
    FfxFloat32 fCar = 0.0f;
    FFX_UNROLL
    for (FfxInt32 i = 0; i < 4; ++i)
    {
        const FfxInt32x2 iTap = data.iBasePos + data.iOffsets[i];
        if (data.fWeights[i] > fReconstructedDepthBilinearWeightThreshold && IsOnScreen(iTap, RenderSize()))
        {
            const FfxFloat32x2 fField = LarpLoadField(iTap);
            fCar = ffxMax(fCar, LarpCarness(iChannel == 0 ? fField.x : fField.y));
        }
    }
    return fCar;
}
#endif

// LARP: the mask as our interpolation pass reads it (patches/fsr3-car-shadow.patch):
// each channel n / 255, n = 16 * validity (0 to 15) + the zone's weight (1 to
// 14; 0 or 15 none). AMD's 0 and 1 read the same either way.
FfxFloat32 LarpMaskValue(FfxFloat32 fValid, FfxFloat32 fZone)
{
    const FfxFloat32 fZoneSteps = fZone > 0.0f ? clamp(round(fZone * 14.0f), 1.0f, 14.0f) : (fValid >= 1.0f ? 15.0f : 0.0f);
    return (16.0f * round(ffxSaturate(fValid) * 15.0f) + fZoneSteps) / 255.0f;
}
void computeDisocclusionMask(FfxInt32x2 iPxPos)
{
    FfxFloat32 fDilatedDepth = LoadEstimatedInterpolationFrameDepth(iPxPos);

    FfxFloat32x2 fDepthUv = (iPxPos + 0.5f) / RenderSize();
    FfxFloat32 fCurrentDepthViewSpace = ConvertFromDeviceDepthToViewSpace(fDilatedDepth);

    VectorFieldEntry gameMv;
    LoadInpaintedGameFieldMv(fDepthUv, gameMv);
#if defined(FFX_FRAMEINTERPOLATION_BIND_SRV_DISTORTION_FIELD)
    // LARP: next to the car, the road's own vector where AMD's field has a hole.
    if (all(GetDistortionFieldSize() == RenderSize()) && LarpShadowZoneAt(iPxPos) > 0.0f)
    {
        LarpFillGameMvBelow(fDepthUv, gameMv);
    }
#endif

    const FfxFloat32 fDepthClipInterpolatedToPrevious   = 1.0f - ComputeDepthClip(0, fDepthUv + gameMv.fMotionVector, fDilatedDepth);
    const FfxFloat32 fDepthClipInterpolatedToCurrent    = 1.0f - ComputeDepthClip(1, fDepthUv - gameMv.fMotionVector, fDilatedDepth);
    FfxFloat32x2 fDisocclusionMask = FfxFloat32x2(fDepthClipInterpolatedToPrevious, fDepthClipInterpolatedToCurrent);

    fDisocclusionMask = FfxFloat32x2(FFX_GREATER_THAN_EQUAL(fDisocclusionMask, ffxBroadcast2(FFX_FRAMEINTERPOLATION_EPSILON)));

    // Avoid false disocclusion if primary game vector pointer outside screen area
    const FfxFloat32x2 fSrcMotionVector   = gameMv.fMotionVector * 2.0f;
    const FfxInt32x2   iSamplePosPrevious = FfxInt32x2((fDepthUv + fSrcMotionVector) * RenderSize());
    fDisocclusionMask.x = ffxSaturate(fDisocclusionMask.x + FfxFloat32(!IsOnScreen(iSamplePosPrevious, RenderSize())));

    const FfxInt32x2 iSamplePosCurrent = FfxInt32x2((fDepthUv - fSrcMotionVector) * RenderSize());
    fDisocclusionMask.y = ffxSaturate(fDisocclusionMask.y + FfxFloat32(!IsOnScreen(iSamplePosCurrent, RenderSize())));

    FfxFloat32 fZone = 0.0f;
#if defined(FFX_FRAMEINTERPOLATION_BIND_SRV_DISTORTION_FIELD)
    // LARP: where only one real frame's lookup lands on the car, this pixel
    // is the road the car hid in that frame, so it takes its colour from the
    // other frame alone: as much so as the lookup lands on the car (the strip
    // under it fades), so the change to both frames leaves no line. The
    // interpolation pass samples one-sidedly toward (0, 1) and (1, 0), and with
    // game vectors, not optical flow. Where both lookups land on the car, the
    // vector is the car's own (the vector field keeps the nearest), and the car
    // is interpolated as AMD's pass does it.
    if (all(GetDistortionFieldSize() == RenderSize()))
    {
        const FfxFloat32 fPreviousCar = gameMv.bPosOutside ? 0.0f : LarpCarAt(fDepthUv + gameMv.fMotionVector, 1);
        const FfxFloat32 fCurrentCar  = gameMv.bNegOutside ? 0.0f : LarpCarAt(fDepthUv - gameMv.fMotionVector, 0);
        const FfxFloat32 fOnlyPrevious = fPreviousCar * (1.0f - fCurrentCar);
        const FfxFloat32 fOnlyCurrent  = fCurrentCar * (1.0f - fPreviousCar);
        fDisocclusionMask = ffxLerp(fDisocclusionMask, FfxFloat32x2(0.0f, 1.0f), fOnlyPrevious);
        fDisocclusionMask = ffxLerp(fDisocclusionMask, FfxFloat32x2(1.0f, 0.0f), fOnlyCurrent);
        // Next to the car, where its shadow can fall, also where the car hid
        // the road in one frame: the interpolation pass (ours, which reads the
        // mark) keeps the shadow where it is on screen.
        fZone = LarpShadowZoneAt(iPxPos);
    }
#endif
    fDisocclusionMask = FfxFloat32x2(LarpMaskValue(fDisocclusionMask.x, fZone), LarpMaskValue(fDisocclusionMask.y, fZone));
#if defined(FFX_FRAMEINTERPOLATION_BIND_SRV_DISTORTION_FIELD)
    // LARP: the mask's first pixel carries the zoom on, high byte and low, for
    // the interpolation pass (which reads no field). 0 and 0xffff are never
    // written: they are AMD's 0 and 1, for no zoom known.
    if (all(iPxPos == FfxInt32x2(0, 0)) && all(GetDistortionFieldSize() == RenderSize()))
    {
        const FfxUInt32 iCode = clamp(LarpZoomCode(), 1u, 0xfffeu);
        fDisocclusionMask = FfxFloat32x2(FfxFloat32(iCode >> 8), FfxFloat32(iCode & 0xffu)) / 255.0f;
    }
#endif
    StoreDisocclusionMask(iPxPos, fDisocclusionMask);

}

#endif // FFX_FRAMEINTERPOLATION_DISOCCLUSION_MASK_H
