//! The seven replacements of the ray-traced local shadows' constant-cost path hold the shadow-mask
//! atlas byte as the tiled lighting reads it (issue #2806): `round(63 v) << 2 | (3 - min(class, 3))`.

const PATH: [(&str, &str); 7] = [
    ("002e93a6cc2aa355", include_str!("../../../shaders/replace/002e93a6cc2aa355.compute.hlsl")),
    ("07c93bfb77fecebb", include_str!("../../../shaders/replace/07c93bfb77fecebb.compute.hlsl")),
    ("0e64f14fae060d04", include_str!("../../../shaders/replace/0e64f14fae060d04.compute.hlsl")),
    ("96ccb14ef981fd85", include_str!("../../../shaders/replace/96ccb14ef981fd85.compute.hlsl")),
    ("b1eb5db361c10621", include_str!("../../../shaders/replace/b1eb5db361c10621.compute.hlsl")),
    ("c07823591d4c66c0", include_str!("../../../shaders/replace/c07823591d4c66c0.compute.hlsl")),
    ("dbdbf36298727135", include_str!("../../../shaders/replace/dbdbf36298727135.compute.hlsl")),
];

fn code(source: &str) -> String {
    source.lines().map(|l| l.split("//").next().unwrap_or("")).collect::<Vec<_>>().join("\n")
}

#[test]
fn every_store_and_read_takes_the_lightings_layout() {
    for (hash, source) in PATH {
        let code = code(source);
        assert!(code.contains("mad(63.0f, "), "{hash}: stores the byte");
        assert!(!code.contains("mad(63.0f, sqrt("), "{hash}: stores a square root");
        assert!(!code.contains("asuint(sqrt(asfloat("), "{hash}: stores a square root");
        assert!(code.contains("(3u - min(3u, "), "{hash}: stores the class inverted");
        assert!(code.contains(" & 3u"), "{hash}: reads the class");
        assert!(!code.contains(">> 6u) & 3u"), "{hash}: reads the console's class bits");
    }
}

/// Each place where a ray joins the mean of a settled pixel takes it at 1/10.
#[test]
fn a_settled_pixel_takes_a_new_ray_at_a_tenth() {
    for (hash, places) in [
        ("96ccb14ef981fd85", 8),
        ("0e64f14fae060d04", 4),
        ("002e93a6cc2aa355", 2),
        ("dbdbf36298727135", 2),
        ("07c93bfb77fecebb", 1),
    ] {
        let source = PATH.iter().find(|p| p.0 == hash).expect("one of the path").1;
        assert_eq!(code(source).matches("? 10.0f : asfloat(").count(), places, "{hash}");
    }
}
