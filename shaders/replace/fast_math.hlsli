#ifndef LARP_FAST_MATH_HLSLI
#define LARP_FAST_MATH_HLSLI

// Relaxed builds allow contraction and ordinary zero times infinity/NaN.
// Generated code often shares the zero tests or the product between uses.
#ifdef LARP_FAST_REPLACE
// Pairwise maxima reduce to the median. With one NaN, min/max
// select the numeric operands and leave the lower of the other two.
float fastMedian(float a, float b, float c)
{
    return min(min(max(a, b), max(b, c)), max(a, c));
}

// Phase denominators are 1 + g*g - 2*g*cos(theta). For positive
// bases the reciprocal cube of the square root avoids log and exp.
float inversePhasePower(float x)
{
    float r = rsqrt(x);
    return r * r * r;
}

#define LARP_PRECISE
#define LARP_GUARDED_PRODUCT(zero, value) (value)
#else
#define LARP_PRECISE precise
#define LARP_GUARDED_PRODUCT(zero, value) ((zero) ? 0.0f : (value))
#endif
#define LARP_LEGACY_MUL(a, b) LARP_GUARDED_PRODUCT(((a) == 0.0f) | ((b) == 0.0f), (a) * (b))

#endif
