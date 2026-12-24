// The entries of `by_hash::HEAT_HAZE`: data only, read by the code there.
//
// The heat haze (the air shimmering over hot ground and far islands) is drawn by the four
// `PS_EarlyComposite_HeatHaze_*` programs and the two `CS_*ApplyDiffusionInScattering_HeatHaze`
// ones. Each has its own path without the haze: the composite's branch past the distortion
// (after its constants at 0x118), and the scattering's arm for lanes whose haze is below 1e-5.
// Each entry sends every pixel or lane that way; the scattering itself stays. Where to cut was
// found by VODKA's matchers (`emit/postfx.rs`, GPL-3.0); these are their results on the title's
// programs.
&[
    // PS_EarlyComposite_HeatHaze_Simple_Downsample (1965252b040ab7a1): s_cbranch_vccnz over the distortion, made s_branch
    Code { len: 2752, fnv: 0x2f7e_db6a_e665_dda0, from: 0x38c, to: 0x390, words: &[0xBF82_012B], every_host: true },
    // CS_ApplyDiffusionInScattering_HeatHaze (2c2075d881142585): s_and_saveexec_b64 s[74:75], vcc made s_or_saveexec_b64 s[74:75], exec: every lane stays, and SCC is set as before
    Code { len: 3520, fnv: 0x17d7_3901_0876_fb73, from: 0x138, to: 0x13c, words: &[0xBECA_257E], every_host: true },
    // PS_EarlyComposite_HeatHaze_Double (2ec90dde3a54bd61): s_cbranch_vccnz over the distortion, made s_branch
    Code { len: 2624, fnv: 0xcb91_0d18_eeae_ca44, from: 0x368, to: 0x36c, words: &[0xBF82_012A], every_host: true },
    // PS_EarlyComposite_HeatHaze_Double_Downsample (6866a329e6c04b06): s_cbranch_vccnz over the distortion, made s_branch
    Code { len: 2816, fnv: 0x110b_5f53_7000_681d, from: 0x38c, to: 0x390, words: &[0xBF82_012B], every_host: true },
    // CS_IndirectApplyDiffusionInScattering_HeatHaze (731a39171b568298): v_cmpx_eq_u32 0, v.. made s_nop: exec is already the saved mask
    Code { len: 3584, fnv: 0x5e36_9f20_2228_936c, from: 0x1c4, to: 0x1c8, words: &[0xBF80_0000], every_host: true },
    // PS_EarlyComposite_HeatHaze_Simple (82d44f765c54eb89): s_cbranch_vccnz over the distortion, made s_branch
    Code { len: 2560, fnv: 0x8191_5c3f_105b_fb2d, from: 0x368, to: 0x36c, words: &[0xBF82_012A], every_host: true },
]
