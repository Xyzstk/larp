// The entries of `by_hash::SHADOW_ATLAS`: data only, read by the code there. They hold only where
// all seven replacements named below are used (`by_hash::use_linear_shadow_atlas`): without them
// every pass of the path keeps the console's layout.
&[
    // The shadow-mask atlas of the ray-traced local shadows' constant-cost path (issue #2806): 8x8
    // tiles of bytes that the tiled lighting (TL_PS_*, e.g. 1cd9bc634417a981 at 0x2a98-0x2ab8)
    // reads as a plain linear visibility, byte / 255, and that the passes of the path write as
    // `min(class, 3) << 6 | round(63 sqrt(v))` and read back the same way. Read by the lighting, a
    // fully shadowed settled pixel (0xC0) is lit at 192/255, and a square root lights a dark
    // penumbra up to four times too much. The layer's layout, in every writer and reader of the
    // atlas, is `round(63 v) << 2 | (3 - min(class, 3))`: the lighting reads v to within 3/255, and
    // a settled pixel (class 3) adds nothing. The seven replacements of the path hold it in
    // shaders/replace (96ccb14ef981fd85, 0e64f14fae060d04, 002e93a6cc2aa355, 07c93bfb77fecebb,
    // dbdbf36298727135, b1eb5db361c10621, c07823591d4c66c0); the two translated writers are below.
    // The value above the class, and the places in these two programs: VODKA (GPL-3.0).
    //
    // eb9a057a81d18c42, CS_TraceShadowRays_ScreenSpaceOnlyFullRes, stores `round(63 sqrt(v))`,
    // class 0, from v5 (0x60d0-0x60ec), copied to v6..v8 (0x63b8-0x63d0), into the atlas and its
    // twin (0x6404, 0x6410). Room for the shift and the class: the square root goes, and of two
    // `s_mov_b64 .., exec` that save the same exec (0x60d8 into s[36:37], 0x60dc into s[6:7]) the
    // second, whose one read (0x6318) takes s[36:37] instead; nothing writes s[36:37] after it.
    // Nothing branches into 0x60d0..0x60f0.
    Code {
        len: 29632,
        fnv: 0x40c3_10aa_bce1_82f4,
        from: 0x60d0,
        to: 0x60d4,
        every_host: true,
        words: &[
            0xBEA4_047E, // 60d0 s_mov_b64 s[36:37], exec (the title's at 0x60d8)
        ],
    },
    Code {
        len: 29632,
        fnv: 0x40c3_10aa_bce1_82f4,
        from: 0x60d8,
        to: 0x60f0,
        every_host: true,
        words: &[
            0xD54B_0005, // 60d8 v_fma_f32 v5, 63.0, v5, 0.5 (the title's at 0x60e0)
            0x03C2_0AFF,
            0x427C_0000,
            0x7E0A_0F05, // 60e4 v_cvt_u32_f32 v5, v5 (0x60ec)
            0xD76F_0005, // 60e8 v_lshl_or_b32 v5, v5, 2, 3: class 0
            0x020D_0505,
        ],
    },
    Code {
        len: 29632,
        fnv: 0x40c3_10aa_bce1_82f4,
        from: 0x6318,
        to: 0x631c,
        every_host: true,
        words: &[
            0xBEFE_0424, // 6318 s_mov_b64 exec, s[36:37] (s[6:7] in the title's code)
        ],
    },
    // e6ac855a4cddb16d, CS_TraceShadowRays_ScreenSpaceOnlyCheckerboard, stores two values into the
    // atlas and its twin (0x70a8, 0x70b0): the lane's own, v5 (0x6ccc-0x6cec), class 0, and the
    // other pixel's of the checkerboard pair, v6 at 0x704c: a neighbour's v5 (`quad_perm` copies at
    // 0x6f5c, 0x6f64, 0x6f9c) or `min(class, 3) << 6 | value` made at 0x6f94. Room at 0x6ccc: the
    // square root goes, and `s_and_b32 s0, s80, exec_lo` (0x6cd4) with `s_and_b32 s39, exec_lo, s0`
    // (0x6cdc) become one `s_and_b32 s39, s80, exec_lo`, the same s39 and SCC; s0 is read nowhere
    // else before it is written again, and nothing branches into 0x6ccc..0x6cf0. At 0x6f80 the
    // class is at most 1 (v7 is a clamped value rounded, 0x6b9c, 0x6f54, 0x6f70), so `v_min_u32`
    // has no effect there and its place takes the inversion.
    Code {
        len: 32896,
        fnv: 0x342a_9848_c7dc_1377,
        from: 0x6ccc,
        to: 0x6cd0,
        every_host: true,
        words: &[
            0x8727_7E50, // 6ccc s_and_b32 s39, s80, exec_lo (0x6cd4 and 0x6cdc)
        ],
    },
    Code {
        len: 32896,
        fnv: 0x342a_9848_c7dc_1377,
        from: 0x6cd4,
        to: 0x6cf0,
        every_host: true,
        words: &[
            0xBEA4_037E, // 6cd4 s_mov_b32 s36, exec_lo (the title's at 0x6cd8)
            0xD54B_0009, // 6cd8 v_fma_f32 v9, 63.0, v9, 0.5 (0x6ce0)
            0x03C2_12FF,
            0x427C_0000,
            0x7E0A_0F09, // 6ce4 v_cvt_u32_f32 v5, v9 (0x6cec)
            0xD76F_0005, // 6ce8 v_lshl_or_b32 v5, v5, 2, 3: class 0
            0x020D_0505,
        ],
    },
    Code {
        len: 32896,
        fnv: 0x342a_9848_c7dc_1377,
        from: 0x6f50,
        to: 0x6f54,
        every_host: true,
        words: &[
            0x7E0C_0307, // 6f50 v_mov_b32 v6, v7 (v_sqrt_f32 v6, v7)
        ],
    },
    Code {
        len: 32896,
        fnv: 0x342a_9848_c7dc_1377,
        from: 0x6f80,
        to: 0x6f84,
        every_host: true,
        words: &[
            0x4C0E_0E83, // 6f80 v_sub_nc_u32 v7, 3, v7 (v_min_u32 v7, 3, v7)
        ],
    },
    Code {
        len: 32896,
        fnv: 0x342a_9848_c7dc_1377,
        from: 0x6f94,
        to: 0x6f9c,
        every_host: true,
        words: &[
            0xD76F_0006, // 6f94 v_lshl_or_b32 v6, v6, 2, v7 (v6, v7, 6, v6)
            0x041D_0506,
        ],
    },
]
