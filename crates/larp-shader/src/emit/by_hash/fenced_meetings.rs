// The entries of `by_hash::FENCED_MEETINGS`: data only, read by the code there (which says what
// an entry means); not part of the translator's identity (`crate::sources`): each
// program's cache key takes what applies to it (`crate::emit::rules_for`).
&[
    // The six forms of CS_Slod_Batch*, which pick the groups of far trees to draw. Every thread
    // adds what it kept to counts in buffers. Then one thread takes 1 off a count of the batch
    // and hands the old value to the others through LDS, and the group that took the last one
    // reads the counts and writes the draws. As two host waves the halves of a group meet at
    // exactly these two places, for the LDS dword. Without a fence for the buffers there, the
    // last group can read counts that lack another's adds: trees are gone for a frame.
    0x1c4b_3c05_47e3_e6fa, // CS_Slod_BatchCull
    0x651c_3e09_4924_61e5, // CS_Slod_BatchCull_ImposterOnly
    0x038b_dace_6570_bb21, // CS_Slod_BatchCullReflect
    0x508b_d37c_5156_bbe2, // CS_Slod_BatchNoCull
    0xa808_75c4_2562_d595, // CS_Slod_BatchCull_ValidateInst
    0x6798_8243_e32a_d516, // CS_Slod_BatchCull_ValidateInstInv
]
