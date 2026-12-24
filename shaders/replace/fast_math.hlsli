#ifndef LARP_FAST_MATH_HLSLI
#define LARP_FAST_MATH_HLSLI

// Relaxed builds allow contraction and other groupings.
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
#else
#define LARP_PRECISE precise
#endif

// Zero times infinity or NaN is zero, in relaxed builds too. The programs
// divide by zero where a feature is off and drop the result with a zero
// factor. Without the rule that factor makes a NaN of it. Generated code often
// shares the zero tests or the product between uses.
#define LARP_GUARDED_PRODUCT(zero, value) ((zero) ? 0.0f : (value))
#define LARP_LEGACY_MUL(a, b) LARP_GUARDED_PRODUCT(((a) == 0.0f) | ((b) == 0.0f), (a) * (b))

// The same product, for two factors that are finite as long as the loaded
// values are. Relaxed builds can then leave the zero tests out.
#ifdef LARP_FAST_REPLACE
#define LARP_FINITE_MUL(a, b) ((a) * (b))
#else
#define LARP_FINITE_MUL(a, b) LARP_LEGACY_MUL(a, b)
#endif

#endif
