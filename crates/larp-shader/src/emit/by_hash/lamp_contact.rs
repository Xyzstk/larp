// The entries of `by_hash::LAMP_CONTACT`: data only, read by the code there.
//
// `CS_GenerateShadowMasks*` draw the shadows of local lights into the screen's masks. Behind
// the shadow map's result they march 12 samples through the screen's depth toward the light,
// moved at random per pixel and frame, and multiply the two. The march is skipped, with a
// result of 1, for a light whose bit 16 is clear: `s_and_b32 s, s, 0x10000`,
// `s_cmp_eq_u32 s, 0`, `s_cbranch_scc1`. Each entry makes that branch `s_branch`.
&[
    // CS_GenerateShadowMasks_HairOnly (0a5ecfee6b79e13b)
    Code { len: 32000, fnv: 0x8708_60ae_124f_5e52, from: 0x6724, to: 0x6728, words: &[0xBF82_0246], every_host: true },
    // CS_GenerateShadowMasks_Raytraced (12b0005a30bc18a9)
    Code { len: 31808, fnv: 0x3fa6_5cf5_3ea5_873a, from: 0x66a4, to: 0x66a8, words: &[0xBF82_0242], every_host: true },
    // CS_GenerateShadowMasks_Checkerboard (208e39fafbdf639d)
    Code { len: 35648, fnv: 0x12d7_c9c6_f710_dfbd, from: 0x6678, to: 0x667c, words: &[0xBF82_02C3], every_host: true },
    // CS_GenerateShadowMasks_Checkerboard_NoHair (5cf00dc39042edaf)
    Code { len: 35712, fnv: 0xb6e6_48d7_6401_6f9a, from: 0x66a8, to: 0x66ac, words: &[0xBF82_02C3], every_host: true },
    // CS_GenerateShadowMasks_RaytracedCheckerboard (b53dd5baea7ac7da)
    Code { len: 35264, fnv: 0x2dd6_71a2_93de_3418, from: 0x6de8, to: 0x6dec, words: &[0xBF82_02C3], every_host: true },
    // CS_GenerateShadowMasks (bc76c37f9fa3672b)
    Code { len: 31936, fnv: 0x5dbe_0b93_a1d6_b7b4, from: 0x66f4, to: 0x66f8, words: &[0xBF82_0246], every_host: true },
]
