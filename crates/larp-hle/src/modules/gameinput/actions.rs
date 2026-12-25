//! Direct title-action bindings, separate from the controller mapping.
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use super::{A, B, KeyState, PadState, RIGHT_SHOULDER, X, Y, mouse};

#[cfg(windows)]
mod vehicle_ring;
mod controls;

pub(crate) const CATALOG: &[(&str, &str, &str, &str, &[&str])] = &[
    ("action_0", "[000] Unidentified action", "none", "Action 0. Enum boundary rejected by native action registration.", &[]),
    ("input_next_camera", "[001] Next Camera", "V", "Action 1. PC convention; not individually gameplay-verified.", &["action_1"]),
    ("action_2", "[002] Unidentified action", "Tab", "Action 2. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_3", "[003] Unidentified action", "F", "Action 3. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_4", "[004] Unidentified action", "none", "Action 4. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_5", "[005] Unidentified action", "Right", "Action 5. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("input_look_lr", "[006] Look Lr", "MouseX", "Action 6. PC convention; not individually gameplay-verified.", &["action_6"]),
    ("input_look_ud", "[007] Look Ud", "MouseY", "Action 7. PC convention; not individually gameplay-verified.", &["action_7"]),
    ("input_look_up_only", "[008] Look Up Only", "Up", "Action 8. PC convention; not individually gameplay-verified.", &["action_8"]),
    ("input_look_down_only", "[009] Look Down Only", "Down", "Action 9. PC convention; not individually gameplay-verified.", &["action_9"]),
    ("input_look_left_only", "[010] Look Left Only", "Left", "Action 10. PC convention; not individually gameplay-verified.", &["action_10"]),
    ("input_look_right_only", "[011] Look Right Only", "Right", "Action 11. PC convention; not individually gameplay-verified.", &["action_11"]),
    ("input_cinematic_slowmo", "[012] Cinematic Slowmo", "CapsLock", "Action 12. PC convention; not individually gameplay-verified.", &["action_12"]),
    ("input_radial_menu_nav_ud", "[013] Radial Menu Nav Ud", "MouseY", "Action 13. PC convention; not individually gameplay-verified.", &["action_13"]),
    ("input_radial_menu_nav_lr", "[014] Radial Menu Nav Lr", "MouseX", "Action 14. PC convention; not individually gameplay-verified.", &["action_14"]),
    ("input_radial_menu_slot_nav_next", "[015] Radial Menu Slot Nav Next", "E", "Action 15. PC convention; not individually gameplay-verified.", &["action_15"]),
    ("input_radial_menu_slot_nav_prev", "[016] Radial Menu Slot Nav Prev", "Q", "Action 16. PC convention; not individually gameplay-verified.", &["action_16"]),
    ("input_radial_menu_slot_nav_next_alternate", "[017] Radial Menu Slot Nav Next Alternate", "WheelUp", "Action 17. PC convention; not individually gameplay-verified.", &["action_17"]),
    ("input_radial_menu_slot_nav_prev_alternate", "[018] Radial Menu Slot Nav Prev Alternate", "WheelDown", "Action 18. PC convention; not individually gameplay-verified.", &["action_18"]),
    ("action_19", "[019] Unidentified action", "F", "Action 19. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_20", "[020] Unidentified action", "Space", "Action 20. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_21", "[021] Unidentified action", "R", "Action 21. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_22", "[022] Unidentified action", "Backspace", "Action 22. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_23", "[023] Unidentified action", "none", "Action 23. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("input_select_next_wheel", "[024] Select Next Wheel", "Mouse3", "Action 24. PC convention; not individually gameplay-verified.", &["action_24"]),
    ("input_select_item_wheel", "[025] Select Item Wheel", "F4", "Action 25. PC convention; not individually gameplay-verified.", &["action_25"]),
    ("input_quick_select_inspect", "[026] Quick Select Inspect", "F, Mouse3", "Action 26. PC convention; not individually gameplay-verified.", &["action_26"]),
    ("input_quick_select_set_for_swap", "[027] Quick Select Set For Swap", "Mouse2", "Action 27. PC convention; not individually gameplay-verified.", &["action_27"]),
    ("input_quick_shortcut_abilities_menu", "[028] Quick Shortcut Abilities Menu", "Space", "Action 28. PC convention; not individually gameplay-verified.", &["action_28"]),
    ("input_quick_select_secondary_nav_next", "[029] Quick Select Secondary Nav Next", "X", "Action 29. PC convention; not individually gameplay-verified.", &["action_29"]),
    ("input_quick_select_secondary_nav_prev", "[030] Quick Select Secondary Nav Prev", "Z", "Action 30. PC convention; not individually gameplay-verified.", &["action_30"]),
    ("input_quick_select_toggle_shortcut_item", "[031] Quick Select Toggle Shortcut Item", "E", "Action 31. PC convention; not individually gameplay-verified.", &["action_31"]),
    ("input_quick_select_put_away_rod", "[032] Quick Select Put Away Rod", "F", "Action 32. PC convention; not individually gameplay-verified.", &["action_32"]),
    ("input_emotes_favorite", "[033] Emotes Favorite", "Mouse1", "Action 33. PC convention; not individually gameplay-verified.", &["action_33"]),
    ("input_emotes_manage", "[034] Emotes Manage", "Mouse3", "Action 34. PC convention; not individually gameplay-verified.", &["action_34"]),
    ("input_emotes_slot_nav_next", "[035] Emotes Slot Nav Next", "E", "Action 35. PC convention; not individually gameplay-verified.", &["action_35"]),
    ("input_select_next_weapon", "[036] Select Next Weapon", "WheelUp", "Action 36. PC convention; not individually gameplay-verified.", &["action_36"]),
    ("input_select_prev_weapon", "[037] Select Prev Weapon", "WheelDown", "Action 37. PC convention; not individually gameplay-verified.", &["action_37"]),
    ("action_38", "[038] Unidentified action", "Space", "Action 38. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("input_skip_cutscene", "[039] Skip Cutscene", "Space", "Action 39. PC convention; not individually gameplay-verified.", &["action_39"]),
    ("input_character_wheel", "[040] Character Wheel", "Alt", "Action 40. PC convention; not individually gameplay-verified.", &["action_40"]),
    ("action_41", "[041] Unidentified action", "Q", "Action 41. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_42", "[042] Unidentified action", "Right", "Action 42. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_43", "[043] Unidentified action", "none", "Action 43. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_44", "[044] Unidentified action", "R", "Action 44. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("input_multiplayer_info", "[045] Multiplayer Info", "Alt", "Action 45. PC convention; not individually gameplay-verified.", &["action_45"]),
    ("action_46", "[046] Unidentified action", "Mouse2", "Action 46. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_47", "[047] Unidentified action", "Mouse1", "Action 47. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("input_sprint", "[048] Sprint", "Shift", "Action 48. Hold to sprint, or double-tap its keyboard key within 300 ms to latch until stopping or pressing again.", &["action_48"]),
    ("input_jump", "[049] Jump", "Space", "Action 49. PC convention; not individually gameplay-verified.", &["action_49"]),
    ("input_enter", "[050] Enter", "F", "Action 50. PC convention; not individually gameplay-verified.", &["action_50"]),
    ("input_attack", "[051] Attack", "Mouse1", "Action 51. PC convention; not individually gameplay-verified.", &["action_51"]),
    ("input_aim", "[052] Aim", "Mouse2", "Action 52. PC convention; not individually gameplay-verified.", &["action_52"]),
    ("action_53", "[053] Unidentified action", "Mouse1", "Action 53. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_54", "[054] Unidentified action", "Q", "Action 54. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("input_look_behind", "[055] Look Behind", "C", "Action 55. PC convention; not individually gameplay-verified.", &["action_55"]),
    ("input_phone", "[056] Phone", "T", "Action 56. Opens the phone; the same key closes it in the phone context.", &["action_56"]),
    ("action_57", "[057] Unidentified action", "Up", "Action 57. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3000; independently editable.", &[]),
    ("action_58", "[058] Unidentified action", "Up", "Action 58. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3000; independently editable.", &[]),
    ("input_special_ability", "[059] Special Ability", "Mouse3", "Action 59. PC convention; not individually gameplay-verified.", &["action_59"]),
    ("input_special_ability_action", "[060] Special Ability Action", "Q", "Action 60. PC convention; not individually gameplay-verified.", &["action_60"]),
    ("action_61", "[061] Unidentified action", "C", "Action 61. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300d; independently editable.", &[]),
    ("action_62", "[062] Unidentified action", "C", "Action 62. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300d; independently editable.", &[]),
    ("action_63", "[063] Unidentified action", "C", "Action 63. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300d; independently editable.", &[]),
    ("action_64", "[064] Unidentified action", "Backspace", "Action 64. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("input_move_lr", "[065] Move Lr", "D, -A", "Action 65. PC convention; not individually gameplay-verified.", &["action_65"]),
    ("input_move_ud", "[066] Move Ud", "S, -W", "Action 66. PC convention; not individually gameplay-verified.", &["action_66"]),
    ("input_move_up_only", "[067] Move Up Only", "W", "Action 67. PC convention; not individually gameplay-verified.", &["action_67"]),
    ("input_move_down_only", "[068] Move Down Only", "S", "Action 68. PC convention; not individually gameplay-verified.", &["action_68"]),
    ("input_move_left_only", "[069] Move Left Only", "A", "Action 69. PC convention; not individually gameplay-verified.", &["action_69"]),
    ("input_move_right_only", "[070] Move Right Only", "D", "Action 70. PC convention; not individually gameplay-verified.", &["action_70"]),
    ("input_duck", "[071] Duck", "Ctrl", "Action 71. PC convention; not individually gameplay-verified.", &["action_71"]),
    ("input_toggle_holster", "[072] Toggle Holster", "Tab", "Action 72. PC convention; not individually gameplay-verified.", &["action_72"]),
    ("action_73", "[073] Unidentified action", "Tab", "Action 73. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("input_open_wheel_menu", "[074] Open Wheel Menu", "Tab", "Action 74. PC convention; not individually gameplay-verified.", &["action_74", "weapon_wheel", "lb"]),
    ("action_75", "[075] Unidentified action", "Tab", "Action 75. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_76", "[076] Unidentified action", "F", "Action 76. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("input_pickup", "[077] Pickup", "E", "Action 77. PC convention; not individually gameplay-verified.", &["action_77"]),
    ("input_ignite", "[078] Ignite", "F", "Action 78. PC convention; not individually gameplay-verified.", &["action_78"]),
    ("input_sniper_zoom", "[079] Sniper Zoom", "WheelUp, -WheelDown", "Action 79. PC convention; not individually gameplay-verified.", &["action_79"]),
    ("input_sniper_zoom_in_only", "[080] Sniper Zoom In Only", "WheelUp", "Action 80. PC convention; not individually gameplay-verified.", &["action_80"]),
    ("input_sniper_zoom_out_only", "[081] Sniper Zoom Out Only", "WheelDown", "Action 81. PC convention; not individually gameplay-verified.", &["action_81"]),
    ("input_sniper_zoom_in_secondary", "[082] Sniper Zoom In Secondary", "WheelUp", "Action 82. PC convention; not individually gameplay-verified.", &["action_82"]),
    ("input_sniper_zoom_out_secondary", "[083] Sniper Zoom Out Secondary", "WheelDown", "Action 83. PC convention; not individually gameplay-verified.", &["action_83"]),
    ("input_toggle_weapon_scope", "[084] Toggle Weapon Scope", "WheelUp", "Action 84. PC convention; not individually gameplay-verified.", &["action_84"]),
    ("action_85", "[085] Unidentified action", "Right", "Action 85. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("input_cover", "[086] Cover", "Q", "Action 86. PC convention; not individually gameplay-verified.", &["action_86"]),
    ("action_87", "[087] Unidentified action", "Q", "Action 87. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("input_cover_transition", "[088] Cover Transition", "Space", "Action 88. PC convention; not individually gameplay-verified.", &["action_88"]),
    ("input_reload", "[089] Reload", "R", "Action 89. PC convention; not individually gameplay-verified.", &["action_89"]),
    ("input_talk", "[090] Talk", "E", "Action 90. PC convention; not individually gameplay-verified.", &["action_90"]),
    ("input_detonate", "[091] Detonate", "G", "Action 91. PC convention; not individually gameplay-verified.", &["action_91"]),
    ("input_hud_special", "[092] Hud Special", "Alt", "Action 92. PC convention; not individually gameplay-verified.", &["action_92"]),
    ("input_arrest", "[093] Arrest", "F", "Action 93. PC convention; not individually gameplay-verified.", &["action_93"]),
    ("action_94", "[094] Unidentified action", "none", "Action 94. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("input_accurate_aim", "[095] Accurate Aim", "WheelUp", "Action 95. PC convention; not individually gameplay-verified.", &["action_95"]),
    ("input_switch_shoulder", "[096] Switch Shoulder", "X", "Action 96. PC convention; not individually gameplay-verified.", &["action_96"]),
    ("action_97", "[097] Unidentified action", "Left", "Action 97. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("input_iron_sight", "[098] Iron Sight", "WheelUp", "Action 98. PC convention; not individually gameplay-verified.", &["action_98"]),
    ("input_aim_in_air", "[099] Aim In Air", "U", "Action 99. PC convention; not individually gameplay-verified.", &["action_99"]),
    ("input_switch_firing_mode", "[100] Switch Firing Mode", "B", "Action 100. PC convention; not individually gameplay-verified.", &["action_100"]),
    ("input_context", "[101] Context", "F", "Action 101. PC convention; not individually gameplay-verified.", &["action_101"]),
    ("input_context_secondary", "[102] Context Secondary", "F", "Action 102. PC convention; not individually gameplay-verified.", &["action_102"]),
    ("input_weapon_special", "[103] Weapon Special", "F", "Action 103. PC convention; not individually gameplay-verified.", &["action_103"]),
    ("input_weapon_special_two", "[104] Weapon Special Two", "E", "Action 104. PC convention; not individually gameplay-verified.", &["action_104"]),
    ("input_dive", "[105] Dive", "Ctrl", "Action 105. PC convention; not individually gameplay-verified.", &["action_105"]),
    ("input_drop_weapon", "[106] Drop Weapon", "Delete", "Action 106. PC convention; not individually gameplay-verified.", &["action_106"]),
    ("input_drop_ammo", "[107] Drop Ammo", "Insert", "Action 107. PC convention; not individually gameplay-verified.", &["action_107"]),
    ("action_108", "[108] Unidentified action", "Q", "Action 108. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_109", "[109] Unidentified action", "none", "Action 109. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_110", "[110] Unidentified action", "Q", "Action 110. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_111", "[111] Unidentified action", "R", "Action 111. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("input_focus_cam", "[112] Focus Cam", "V", "Action 112. PC convention; not individually gameplay-verified.", &["action_112"]),
    ("action_113", "[113] Unidentified action", "C", "Action 113. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300d; independently editable.", &[]),
    ("input_inspect_zoom", "[114] Inspect Zoom", "WheelUp, -WheelDown", "Action 114. PC convention; not individually gameplay-verified.", &["action_114"]),
    ("action_115", "[115] Unidentified action", "Mouse1", "Action 115. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("input_inspect_lr", "[116] Inspect Lr", "MouseX", "Action 116. PC convention; not individually gameplay-verified.", &["action_116"]),
    ("input_inspect_ud", "[117] Inspect Ud", "MouseY", "Action 117. PC convention; not individually gameplay-verified.", &["action_117"]),
    ("action_118", "[118] Unidentified action", "Backspace", "Action 118. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_119", "[119] Unidentified action", "F", "Action 119. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_120", "[120] Unidentified action", "Space", "Action 120. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_121", "[121] Unidentified action", "Backspace", "Action 121. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("input_dynamic_scenario", "[122] Dynamic Scenario", "F", "Action 122. PC convention; not individually gameplay-verified.", &["action_122"]),
    ("action_123", "[123] Unidentified action", "Backspace", "Action 123. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("input_player_menu", "[124] Player Menu", "Z", "Action 124. PC convention; not individually gameplay-verified.", &["action_124"]),
    ("action_125", "[125] Unidentified action", "V", "Action 125. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300e; independently editable.", &[]),
    ("input_open_emote_wheel", "[126] Open Emote Wheel", "Tab", "Action 126. PC convention; not individually gameplay-verified.", &["action_126"]),
    ("input_emote_group_link", "[127] Emote Group Link", "Tab", "Action 127. PC convention; not individually gameplay-verified.", &["action_127"]),
    ("input_emote_group_link_horse", "[128] Emote Group Link Horse", "Tab", "Action 128. PC convention; not individually gameplay-verified.", &["action_128"]),
    ("input_reveal_hud", "[129] Reveal Hud", "Alt", "Action 129. PC convention; not individually gameplay-verified.", &["action_129"]),
    ("input_select_radar_mode", "[130] Select Radar Mode", "Alt", "Action 130. PC convention; not individually gameplay-verified.", &["action_130"]),
    ("action_131", "[131] Unidentified action", "Down", "Action 131. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3002; independently editable.", &[]),
    ("input_simple_radar", "[132] Simple Radar", "Z", "Action 132. PC convention; not individually gameplay-verified.", &["action_132"]),
    ("input_expand_radar", "[133] Expand Radar", "X", "Action 133. PC convention; not individually gameplay-verified.", &["action_133"]),
    ("input_regular_radar", "[134] Regular Radar", "C", "Action 134. PC convention; not individually gameplay-verified.", &["action_134"]),
    ("action_135", "[135] Unidentified action", "Mouse1", "Action 135. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("input_surrender", "[136] Surrender", "F", "Action 136. PC convention; not individually gameplay-verified.", &["action_136"]),
    ("input_stop_leading_animal", "[137] Stop Leading Animal", "F", "Action 137. PC convention; not individually gameplay-verified.", &["action_137"]),
    ("input_cinematic_cam", "[138] Cinematic Cam", "V", "Action 138. PC convention; not individually gameplay-verified.", &["action_138"]),
    ("action_139", "[139] Unidentified action", "V", "Action 139. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3002, 0x3008; independently editable.", &[]),
    ("input_cinematic_cam_hold", "[140] Cinematic Cam Hold", "V", "Action 140. PC convention; not individually gameplay-verified.", &["action_140"]),
    ("input_cinematic_cam_change_shot", "[141] Cinematic Cam Change Shot", "C", "Action 141. PC convention; not individually gameplay-verified.", &["action_141"]),
    ("input_cinematic_cam_ud", "[142] Cinematic Cam Ud", "MouseY", "Action 142. PC convention; not individually gameplay-verified.", &["action_142"]),
    ("input_cinematic_cam_up_only", "[143] Cinematic Cam Up Only", "Up", "Action 143. PC convention; not individually gameplay-verified.", &["action_143"]),
    ("input_cinematic_cam_down_only", "[144] Cinematic Cam Down Only", "Down", "Action 144. PC convention; not individually gameplay-verified.", &["action_144"]),
    ("input_cinematic_cam_lr", "[145] Cinematic Cam Lr", "MouseX", "Action 145. PC convention; not individually gameplay-verified.", &["action_145"]),
    ("input_animal_play_dead", "[146] Animal Play Dead", "Space", "Action 146. PC convention; not individually gameplay-verified.", &["action_146"]),
    ("input_context_a", "[147] Context A", "Space", "Action 147. PC convention; not individually gameplay-verified.", &["action_147"]),
    ("input_context_b", "[148] Context B", "B", "Action 148. PC convention; not individually gameplay-verified.", &["action_148"]),
    ("input_context_x", "[149] Context X", "R", "Action 149. PC convention; not individually gameplay-verified.", &["action_149"]),
    ("input_context_y", "[150] Context Y", "F", "Action 150. PC convention; not individually gameplay-verified.", &["action_150"]),
    ("input_context_lt", "[151] Context Lt", "Mouse2", "Action 151. PC convention; not individually gameplay-verified.", &["action_151"]),
    ("input_context_rt", "[152] Context Rt", "Mouse1", "Action 152. PC convention; not individually gameplay-verified.", &["action_152"]),
    ("input_context_action", "[153] Context Action", "F", "Action 153. PC convention; not individually gameplay-verified.", &["action_153"]),
    ("input_veh_move_lr", "[154] Veh Move Lr", "D, -A", "Action 154. PC convention; not individually gameplay-verified.", &["action_154"]),
    ("input_veh_move_ud", "[155] Veh Move Ud", "S, -W", "Action 155. PC convention; not individually gameplay-verified.", &["action_155"]),
    ("input_veh_move_up_only", "[156] Veh Move Up Only", "W", "Action 156. PC convention; not individually gameplay-verified.", &["action_156"]),
    ("input_veh_move_down_only", "[157] Veh Move Down Only", "S", "Action 157. PC convention; not individually gameplay-verified.", &["action_157"]),
    ("input_veh_move_left_only", "[158] Veh Move Left Only", "A", "Action 158. PC convention; not individually gameplay-verified.", &["action_158"]),
    ("input_veh_move_right_only", "[159] Veh Move Right Only", "D", "Action 159. PC convention; not individually gameplay-verified.", &["action_159"]),
    ("input_veh_gun_lr", "[160] Veh Gun Lr", "MouseX", "Action 160. PC convention; not individually gameplay-verified.", &["action_160"]),
    ("input_veh_gun_ud", "[161] Veh Gun Ud", "MouseY", "Action 161. PC convention; not individually gameplay-verified.", &["action_161"]),
    ("input_veh_aim", "[162] Veh Aim", "Mouse2", "Action 162. PC convention; not individually gameplay-verified.", &["action_162"]),
    ("input_veh_attack", "[163] Veh Attack", "Mouse1", "Action 163. PC convention; not individually gameplay-verified.", &["action_163"]),
    ("action_164", "[164] Unidentified action", "R", "Action 164. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("input_veh_accelerate", "[165] Veh Accelerate", "W", "Action 165. PC convention; not individually gameplay-verified.", &["action_165"]),
    ("input_veh_brake", "[166] Veh Brake", "S", "Action 166. PC convention; not individually gameplay-verified.", &["action_166"]),
    ("input_veh_duck", "[167] Veh Duck", "X", "Action 167. PC convention; not individually gameplay-verified.", &["action_167"]),
    ("input_veh_headlight", "[168] Veh Headlight", "Right", "Action 168. Native vehicle directional control; distinct from the next-headlight action.", &["action_168"]),
    ("input_veh_exit", "[169] Veh Exit", "F", "Action 169. PC convention; not individually gameplay-verified.", &["action_169"]),
    ("input_veh_handbrake", "[170] Veh Handbrake", "Space", "Action 170. PC convention; not individually gameplay-verified.", &["action_170"]),
    ("action_171", "[171] Unidentified action", "Q", "Action 171. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_172", "[172] Unidentified action", "Backspace", "Action 172. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("input_veh_next_radio", "[173] Veh Next Radio", "E", "Action 173. PC convention; not individually gameplay-verified.", &["action_173"]),
    ("input_veh_prev_radio", "[174] Veh Prev Radio", "Q", "Action 174. PC convention; not individually gameplay-verified.", &["action_174"]),
    ("input_veh_next_radio_track", "[175] Veh Next Radio Track", "PageUp", "Action 175. PC convention; not individually gameplay-verified.", &["action_175"]),
    ("input_veh_prev_radio_track", "[176] Veh Prev Radio Track", "PageDown", "Action 176. PC convention; not individually gameplay-verified.", &["action_176"]),
    ("input_veh_horn", "[177] Veh Horn", "G", "Action 177. PC convention; not individually gameplay-verified.", &["action_177"]),
    ("input_veh_fly_throttle_up", "[178] Veh Fly Throttle Up", "W", "Action 178. PC convention; not individually gameplay-verified.", &["action_178"]),
    ("input_veh_fly_throttle_down", "[179] Veh Fly Throttle Down", "S", "Action 179. PC convention; not individually gameplay-verified.", &["action_179"]),
    ("action_180", "[180] Unidentified action", "Mouse1", "Action 180. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_181", "[181] Unidentified action", "Mouse2", "Action 181. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("input_veh_fly_yaw_left", "[182] Veh Fly Yaw Left", "A", "Action 182. PC convention; not individually gameplay-verified.", &["action_182"]),
    ("input_veh_fly_yaw_right", "[183] Veh Fly Yaw Right", "D", "Action 183. PC convention; not individually gameplay-verified.", &["action_183"]),
    ("action_184", "[184] Plane Yaw Left", "A", "Action 184. Plane-specific left yaw input.", &[]),
    ("action_185", "[185] Plane Yaw Right", "D", "Action 185. Plane-specific right yaw input.", &[]),
    ("input_veh_passenger_aim", "[186] Veh Passenger Aim", "Mouse2", "Action 186. PC convention; not individually gameplay-verified.", &["action_186"]),
    ("input_veh_passenger_attack", "[187] Veh Passenger Attack", "Mouse1", "Action 187. PC convention; not individually gameplay-verified.", &["action_187"]),
    ("input_veh_stunt_ud", "[188] Veh Stunt Ud", "Num5, -Num8", "Action 188. PC convention; not individually gameplay-verified.", &["action_188"]),
    ("input_veh_select_next_weapon", "[189] Veh Select Next Weapon", "Tab", "Action 189. PC convention; not individually gameplay-verified.", &["action_189"]),
    ("input_veh_select_prev_weapon", "[190] Veh Select Prev Weapon", "LBracket", "Action 190. PC convention; not individually gameplay-verified.", &["action_190"]),
    ("input_veh_roof", "[191] Veh Roof", "H", "Action 191. PC convention; not individually gameplay-verified.", &["action_191"]),
    ("input_veh_jump", "[192] Veh Jump", "Space", "Action 192. PC convention; not individually gameplay-verified.", &["action_192"]),
    ("input_veh_grappling_hook", "[193] Veh Grappling Hook", "E", "Action 193. PC convention; not individually gameplay-verified.", &["action_193"]),
    ("input_veh_shuffle", "[194] Veh Shuffle", "Z", "Action 194. PC convention; not individually gameplay-verified.", &["action_194"]),
    ("input_veh_traversal", "[195] Veh Traversal", "Space", "Action 195. PC convention; not individually gameplay-verified.", &["action_195"]),
    ("action_196", "[196] Unidentified action", "R", "Action 196. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_197", "[197] Unidentified action", "Left", "Action 197. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("input_veh_drop_projectile", "[198] Veh Drop Projectile", "X", "Action 198. PC convention; not individually gameplay-verified.", &["action_198"]),
    ("input_veh_mouse_control_override", "[199] Veh Mouse Control Override", "Mouse1", "Action 199. PC convention; not individually gameplay-verified.", &["action_199"]),
    ("action_200", "[200] Unidentified action", "Shift", "Action 200. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300a; independently editable.", &[]),
    ("action_201", "[201] Unidentified action", "Shift", "Action 201. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300a; independently editable.", &[]),
    ("action_202", "[202] Unidentified action", "Shift", "Action 202. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300a; independently editable.", &[]),
    ("action_203", "[203] Unidentified action", "Shift", "Action 203. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300a; independently editable.", &[]),
    ("action_204", "[204] Unidentified action", "none", "Action 204. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_205", "[205] Unidentified action", "none", "Action 205. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_206", "[206] Unidentified action", "none", "Action 206. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_207", "[207] Unidentified action", "none", "Action 207. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_208", "[208] Unidentified action", "R", "Action 208. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_209", "[209] Unidentified action", "Backspace", "Action 209. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_210", "[210] Unidentified action", "Right", "Action 210. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_211", "[211] Unidentified action", "R", "Action 211. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_212", "[212] Unidentified action", "Backspace", "Action 212. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_213", "[213] Unidentified action", "F", "Action 213. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_214", "[214] Unidentified action", "Backspace", "Action 214. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_215", "[215] Unidentified action", "Right", "Action 215. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_216", "[216] Unidentified action", "Backspace", "Action 216. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_217", "[217] Unidentified action", "F", "Action 217. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("input_veh_fly_roll_lr", "[218] Veh Fly Roll Lr", "L, -J", "Action 218. PC convention; not individually gameplay-verified.", &["action_218"]),
    ("input_veh_fly_roll_left_only", "[219] Veh Fly Roll Left Only", "J", "Action 219. PC convention; not individually gameplay-verified.", &["action_219"]),
    ("input_veh_fly_roll_right_only", "[220] Veh Fly Roll Right Only", "L", "Action 220. PC convention; not individually gameplay-verified.", &["action_220"]),
    ("action_221", "[221] Unidentified action", "D, -A", "Action 221. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("action_222", "[222] Unidentified action", "D, -A", "Action 222. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("action_223", "[223] Unidentified action", "D, -A", "Action 223. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("input_veh_fly_pitch_ud", "[224] Veh Fly Pitch Ud", "K, -I", "Action 224. PC convention; not individually gameplay-verified.", &["action_224"]),
    ("input_veh_fly_pitch_up_only", "[225] Veh Fly Pitch Up Only", "K", "Action 225. PC convention; not individually gameplay-verified.", &["action_225"]),
    ("input_veh_fly_pitch_down_only", "[226] Veh Fly Pitch Down Only", "I", "Action 226. PC convention; not individually gameplay-verified.", &["action_226"]),
    ("action_227", "[227] Unidentified action", "S, -W", "Action 227. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_228", "[228] Unidentified action", "S, -W", "Action 228. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_229", "[229] Unidentified action", "S, -W", "Action 229. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("input_veh_fly_attack", "[230] Veh Fly Attack", "Space", "Action 230. PC convention; not individually gameplay-verified.", &["action_230"]),
    ("action_231", "[231] Unidentified action", "Tab", "Action 231. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_232", "[232] Unidentified action", "Q", "Action 232. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("input_veh_fly_select_next_weapon", "[233] Veh Fly Select Next Weapon", "Tab", "Action 233. PC convention; not individually gameplay-verified.", &["action_233"]),
    ("input_veh_fly_select_prev_weapon", "[234] Veh Fly Select Prev Weapon", "LBracket", "Action 234. PC convention; not individually gameplay-verified.", &["action_234"]),
    ("input_veh_fly_select_target_left", "[235] Veh Fly Select Target Left", "Num7", "Action 235. PC convention; not individually gameplay-verified.", &["action_235"]),
    ("input_veh_fly_select_target_right", "[236] Veh Fly Select Target Right", "Num9", "Action 236. PC convention; not individually gameplay-verified.", &["action_236"]),
    ("input_veh_fly_vertical_flight_mode", "[237] Veh Fly Vertical Flight Mode", "E", "Action 237. PC convention; not individually gameplay-verified.", &["action_237"]),
    ("input_veh_fly_attack_camera", "[238] Veh Fly Attack Camera", "Insert", "Action 238. PC convention; not individually gameplay-verified.", &["action_238"]),
    ("input_veh_fly_mouse_control_override", "[239] Veh Fly Mouse Control Override", "Mouse1", "Action 239. PC convention; not individually gameplay-verified.", &["action_239"]),
    ("input_veh_sub_mouse_control_override", "[240] Veh Sub Mouse Control Override", "Mouse1", "Action 240. PC convention; not individually gameplay-verified.", &["action_240"]),
    ("action_241", "[241] Unidentified action", "none", "Action 241. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_242", "[242] Unidentified action", "Space", "Action 242. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("input_veh_sub_turn_lr", "[243] Veh Sub Turn Lr", "Num6, -Num4", "Action 243. PC convention; not individually gameplay-verified.", &["action_243"]),
    ("input_veh_sub_turn_left_only", "[244] Veh Sub Turn Left Only", "Num4", "Action 244. PC convention; not individually gameplay-verified.", &["action_244"]),
    ("input_veh_sub_turn_right_only", "[245] Veh Sub Turn Right Only", "Num6", "Action 245. PC convention; not individually gameplay-verified.", &["action_245"]),
    ("input_veh_sub_pitch_ud", "[246] Veh Sub Pitch Ud", "Num5, -Num8", "Action 246. PC convention; not individually gameplay-verified.", &["action_246"]),
    ("input_veh_sub_pitch_up_only", "[247] Veh Sub Pitch Up Only", "Num5", "Action 247. PC convention; not individually gameplay-verified.", &["action_247"]),
    ("input_veh_sub_pitch_down_only", "[248] Veh Sub Pitch Down Only", "Num8", "Action 248. PC convention; not individually gameplay-verified.", &["action_248"]),
    ("input_veh_sub_throttle_up", "[249] Veh Sub Throttle Up", "W", "Action 249. PC convention; not individually gameplay-verified.", &["action_249"]),
    ("input_veh_sub_throttle_down", "[250] Veh Sub Throttle Down", "S", "Action 250. PC convention; not individually gameplay-verified.", &["action_250"]),
    ("input_veh_sub_ascend", "[251] Veh Sub Ascend", "Shift", "Action 251. PC convention; not individually gameplay-verified.", &["action_251"]),
    ("input_veh_sub_descend", "[252] Veh Sub Descend", "Ctrl", "Action 252. PC convention; not individually gameplay-verified.", &["action_252"]),
    ("input_veh_sub_turn_hard_left", "[253] Veh Sub Turn Hard Left", "A", "Action 253. PC convention; not individually gameplay-verified.", &["action_253"]),
    ("input_veh_sub_turn_hard_right", "[254] Veh Sub Turn Hard Right", "D", "Action 254. PC convention; not individually gameplay-verified.", &["action_254"]),
    ("input_veh_pushbike_pedal", "[255] Veh Pushbike Pedal", "W", "Action 255. PC convention; not individually gameplay-verified.", &["action_255"]),
    ("action_256", "[256] Unidentified action", "Mouse1", "Action 256. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("input_veh_pushbike_sprint", "[257] Veh Pushbike Sprint", "CapsLock", "Action 257. PC convention; not individually gameplay-verified.", &["action_257"]),
    ("action_258", "[258] Unidentified action", "Space", "Action 258. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("input_veh_pushbike_front_brake", "[259] Veh Pushbike Front Brake", "Q", "Action 259. PC convention; not individually gameplay-verified.", &["action_259"]),
    ("input_veh_pushbike_rear_brake", "[260] Veh Pushbike Rear Brake", "S", "Action 260. PC convention; not individually gameplay-verified.", &["action_260"]),
    ("action_261", "[261] Unidentified action", "Shift", "Action 261. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300a; independently editable.", &[]),
    ("action_262", "[262] Unidentified action", "Backspace", "Action 262. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("input_veh_draft_move_ud", "[263] Veh Draft Move Ud", "S, -W", "Action 263. PC convention; not individually gameplay-verified.", &["action_263"]),
    ("input_veh_draft_turn_lr", "[264] Veh Draft Turn Lr", "D, -A", "Action 264. PC convention; not individually gameplay-verified.", &["action_264"]),
    ("input_veh_draft_move_up_only", "[265] Veh Draft Move Up Only", "W", "Action 265. PC convention; not individually gameplay-verified.", &["action_265"]),
    ("input_veh_draft_move_down_only", "[266] Veh Draft Move Down Only", "S", "Action 266. PC convention; not individually gameplay-verified.", &["action_266"]),
    ("input_veh_draft_turn_left_only", "[267] Veh Draft Turn Left Only", "A", "Action 267. PC convention; not individually gameplay-verified.", &["action_267"]),
    ("input_veh_draft_turn_right_only", "[268] Veh Draft Turn Right Only", "D", "Action 268. PC convention; not individually gameplay-verified.", &["action_268"]),
    ("input_veh_draft_accelerate", "[269] Veh Draft Accelerate", "W", "Action 269. PC convention; not individually gameplay-verified.", &["action_269"]),
    ("input_veh_draft_brake", "[270] Veh Draft Brake", "S", "Action 270. PC convention; not individually gameplay-verified.", &["action_270"]),
    ("input_veh_draft_aim", "[271] Veh Draft Aim", "Mouse2", "Action 271. PC convention; not individually gameplay-verified.", &["action_271"]),
    ("input_veh_draft_attack", "[272] Veh Draft Attack", "Mouse1", "Action 272. PC convention; not individually gameplay-verified.", &["action_272"]),
    ("input_veh_draft_switch_drivers", "[273] Veh Draft Switch Drivers", "Z", "Action 273. PC convention; not individually gameplay-verified.", &["action_273"]),
    ("input_veh_boat_turn_lr", "[274] Veh Boat Turn Lr", "D, -A", "Action 274. PC convention; not individually gameplay-verified.", &["action_274"]),
    ("input_veh_boat_turn_left_only", "[275] Veh Boat Turn Left Only", "A", "Action 275. PC convention; not individually gameplay-verified.", &["action_275"]),
    ("input_veh_boat_turn_right_only", "[276] Veh Boat Turn Right Only", "D", "Action 276. PC convention; not individually gameplay-verified.", &["action_276"]),
    ("input_veh_boat_accelerate", "[277] Veh Boat Accelerate", "W", "Action 277. PC convention; not individually gameplay-verified.", &["action_277"]),
    ("action_278", "[278] Unidentified action", "Mouse1", "Action 278. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_279", "[279] Unidentified action", "Space", "Action 279. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("input_veh_boat_brake", "[280] Veh Boat Brake", "S", "Action 280. PC convention; not individually gameplay-verified.", &["action_280"]),
    ("input_veh_boat_aim", "[281] Veh Boat Aim", "Mouse2", "Action 281. PC convention; not individually gameplay-verified.", &["action_281"]),
    ("input_veh_boat_attack", "[282] Veh Boat Attack", "Mouse1", "Action 282. PC convention; not individually gameplay-verified.", &["action_282"]),
    ("action_283", "[283] Unidentified action", "R", "Action 283. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_284", "[284] Unidentified action", "R", "Action 284. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_285", "[285] Unidentified action", "Mouse1", "Action 285. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_286", "[286] Unidentified action", "Mouse2", "Action 286. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_287", "[287] Unidentified action", "R", "Action 287. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_288", "[288] Unidentified action", "R", "Action 288. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_289", "[289] Unidentified action", "Backspace", "Action 289. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("input_veh_car_turn_lr", "[290] Veh Car Turn Lr", "D, -A", "Action 290. PC convention; not individually gameplay-verified.", &["action_290"]),
    ("input_veh_car_turn_left_only", "[291] Veh Car Turn Left Only", "A", "Action 291. PC convention; not individually gameplay-verified.", &["action_291"]),
    ("input_veh_car_turn_right_only", "[292] Veh Car Turn Right Only", "D", "Action 292. PC convention; not individually gameplay-verified.", &["action_292"]),
    ("input_veh_car_accelerate", "[293] Veh Car Accelerate", "W", "Action 293. PC convention; not individually gameplay-verified.", &["action_293"]),
    ("input_veh_car_brake", "[294] Veh Car Brake", "S", "Action 294. PC convention; not individually gameplay-verified.", &["action_294"]),
    ("input_veh_car_aim", "[295] Veh Car Aim", "Mouse2", "Action 295. PC convention; not individually gameplay-verified.", &["action_295"]),
    ("input_veh_car_attack", "[296] Veh Car Attack", "Mouse1", "Action 296. PC convention; not individually gameplay-verified.", &["action_296"]),
    ("action_297", "[297] Unidentified action", "Backspace", "Action 297. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_298", "[298] Unidentified action", "Left", "Action 298. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_299", "[299] Unidentified action", "R", "Action 299. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("input_veh_handcart_accelerate", "[300] Veh Handcart Accelerate", "W", "Action 300. PC convention; not individually gameplay-verified.", &["action_300"]),
    ("input_veh_handcart_brake", "[301] Veh Handcart Brake", "S", "Action 301. PC convention; not individually gameplay-verified.", &["action_301"]),
    ("action_302", "[302] Unidentified action", "Space", "Action 302. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_303", "[303] Unidentified action", "R", "Action 303. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_304", "[304] Unidentified action", "R", "Action 304. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_305", "[305] Unidentified action", "Q", "Action 305. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_306", "[306] Unidentified action", "S, -W", "Action 306. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_307", "[307] Unidentified action", "Mouse2", "Action 307. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_308", "[308] Unidentified action", "X", "Action 308. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("input_melee_attack", "[309] Melee Attack", "R", "Action 309. PC convention; not individually gameplay-verified.", &["action_309"]),
    ("input_melee_attack_light", "[310] Melee Attack Light", "R", "Action 310. PC convention; not individually gameplay-verified.", &["action_310"]),
    ("input_melee_attack_heavy", "[311] Melee Attack Heavy", "O", "Action 311. PC convention; not individually gameplay-verified.", &["action_311"]),
    ("action_312", "[312] Unidentified action", "R", "Action 312. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_313", "[313] Unidentified action", "Mouse1", "Action 313. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_314", "[314] Unidentified action", "Mouse1", "Action 314. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("input_melee_block", "[315] Melee Block", "Space", "Action 315. PC convention; not individually gameplay-verified.", &["action_315"]),
    ("action_316", "[316] Unidentified action", "Space", "Action 316. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("input_melee_grapple", "[317] Melee Grapple", "B", "Action 317. PC convention; not individually gameplay-verified.", &["action_317"]),
    ("action_318", "[318] Unidentified action", "Mouse1", "Action 318. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_319", "[319] Unidentified action", "Mouse1", "Action 319. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_320", "[320] Unidentified action", "Mouse1", "Action 320. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("input_melee_grapple_attack", "[321] Melee Grapple Attack", "B", "Action 321. PC convention; not individually gameplay-verified.", &["action_321"]),
    ("action_322", "[322] Unidentified action", "R", "Action 322. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_323", "[323] Unidentified action", "R", "Action 323. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_324", "[324] Unidentified action", "R", "Action 324. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_325", "[325] Unidentified action", "Backspace", "Action 325. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_326", "[326] Unidentified action", "S, -W", "Action 326. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_327", "[327] Unidentified action", "S, -W", "Action 327. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_328", "[328] Unidentified action", "D, -A", "Action 328. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("action_329", "[329] Unidentified action", "D, -A", "Action 329. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("action_330", "[330] Unidentified action", "MouseX", "Action 330. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012; independently editable.", &[]),
    ("action_331", "[331] Unidentified action", "MouseX", "Action 331. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012; independently editable.", &[]),
    ("action_332", "[332] Unidentified action", "MouseY", "Action 332. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("action_333", "[333] Unidentified action", "MouseY", "Action 333. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("action_334", "[334] Unidentified action", "MouseY", "Action 334. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("input_parachute_deploy", "[335] Parachute Deploy", "Mouse1", "Action 335. PC convention; not individually gameplay-verified.", &["action_335"]),
    ("input_parachute_detach", "[336] Parachute Detach", "F", "Action 336. PC convention; not individually gameplay-verified.", &["action_336"]),
    ("input_parachute_turn_lr", "[337] Parachute Turn Lr", "D, -A", "Action 337. PC convention; not individually gameplay-verified.", &["action_337"]),
    ("input_parachute_turn_left_only", "[338] Parachute Turn Left Only", "A", "Action 338. PC convention; not individually gameplay-verified.", &["action_338"]),
    ("input_parachute_turn_right_only", "[339] Parachute Turn Right Only", "D", "Action 339. PC convention; not individually gameplay-verified.", &["action_339"]),
    ("input_parachute_pitch_ud", "[340] Parachute Pitch Ud", "S, -W", "Action 340. PC convention; not individually gameplay-verified.", &["action_340"]),
    ("input_parachute_pitch_up_only", "[341] Parachute Pitch Up Only", "W", "Action 341. PC convention; not individually gameplay-verified.", &["action_341"]),
    ("input_parachute_pitch_down_only", "[342] Parachute Pitch Down Only", "S", "Action 342. PC convention; not individually gameplay-verified.", &["action_342"]),
    ("input_parachute_brake_left", "[343] Parachute Brake Left", "Q", "Action 343. PC convention; not individually gameplay-verified.", &["action_343"]),
    ("input_parachute_brake_right", "[344] Parachute Brake Right", "E", "Action 344. PC convention; not individually gameplay-verified.", &["action_344"]),
    ("input_parachute_smoke", "[345] Parachute Smoke", "X", "Action 345. PC convention; not individually gameplay-verified.", &["action_345"]),
    ("input_parachute_precision_landing", "[346] Parachute Precision Landing", "Shift", "Action 346. PC convention; not individually gameplay-verified.", &["action_346"]),
    ("action_347", "[347] Unidentified action", "Tab", "Action 347. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_348", "[348] Unidentified action", "Q", "Action 348. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_349", "[349] Unidentified action", "none", "Action 349. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_350", "[350] Unidentified action", "none", "Action 350. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_351", "[351] Unidentified action", "D, -A", "Action 351. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("action_352", "[352] Unidentified action", "S, -W", "Action 352. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_353", "[353] Unidentified action", "MouseX", "Action 353. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012; independently editable.", &[]),
    ("action_354", "[354] Unidentified action", "MouseY", "Action 354. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("action_355", "[355] Unidentified action", "Shift", "Action 355. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300a; independently editable.", &[]),
    ("action_356", "[356] Unidentified action", "C", "Action 356. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300d; independently editable.", &[]),
    ("action_357", "[357] Unidentified action", "D, -A", "Action 357. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("action_358", "[358] Unidentified action", "S, -W", "Action 358. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_359", "[359] Unidentified action", "R", "Action 359. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_360", "[360] Unidentified action", "R", "Action 360. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_361", "[361] Unidentified action", "C", "Action 361. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300d; independently editable.", &[]),
    ("input_map", "[362] Map", "M", "Action 362. PC convention; not individually gameplay-verified.", &["action_362"]),
    ("action_363", "[363] Unidentified action", "none", "Action 363. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("input_select_weapon_unarmed", "[364] Select Weapon Unarmed", "1", "Action 364. PC convention; not individually gameplay-verified.", &["action_364"]),
    ("input_select_weapon_melee", "[365] Select Weapon Melee", "2", "Action 365. PC convention; not individually gameplay-verified.", &["action_365"]),
    ("input_select_weapon_handgun", "[366] Select Weapon Handgun", "3", "Action 366. PC convention; not individually gameplay-verified.", &["action_366"]),
    ("input_select_weapon_shotgun", "[367] Select Weapon Shotgun", "4", "Action 367. PC convention; not individually gameplay-verified.", &["action_367"]),
    ("input_select_weapon_smg", "[368] Select Weapon Smg", "5", "Action 368. PC convention; not individually gameplay-verified.", &["action_368"]),
    ("input_select_weapon_auto_rifle", "[369] Select Weapon Auto Rifle", "6", "Action 369. PC convention; not individually gameplay-verified.", &["action_369"]),
    ("input_select_weapon_sniper", "[370] Select Weapon Sniper", "7", "Action 370. PC convention; not individually gameplay-verified.", &["action_370"]),
    ("input_select_weapon_heavy", "[371] Select Weapon Heavy", "8", "Action 371. PC convention; not individually gameplay-verified.", &["action_371"]),
    ("input_select_weapon_special", "[372] Select Weapon Special", "9", "Action 372. PC convention; not individually gameplay-verified.", &["action_372"]),
    ("input_save_replay_clip", "[373] Save Replay Clip", "F3", "Action 373. PC convention; not individually gameplay-verified.", &["action_373"]),
    ("input_special_ability_pc", "[374] Special Ability Pc", "Mouse3", "Action 374. PC convention; not individually gameplay-verified.", &["action_374"]),
    ("input_cellphone_cancel", "[375] Cellphone Cancel", "Backspace", "Action 375. PC convention; not individually gameplay-verified.", &["action_375"]),
    ("action_376", "[376] Unidentified action", "Left", "Action 376. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_377", "[377] Unidentified action", "Right", "Action 377. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_378", "[378] Unidentified action", "D, -A", "Action 378. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("action_379", "[379] Unidentified action", "D, -A", "Action 379. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("input_frontend_down", "[380] Frontend Down", "Down", "Action 380. PC convention; not individually gameplay-verified.", &["action_380"]),
    ("input_frontend_up", "[381] Frontend Up", "Up", "Action 381. PC convention; not individually gameplay-verified.", &["action_381"]),
    ("input_frontend_left", "[382] Frontend Left", "Left", "Action 382. PC convention; not individually gameplay-verified.", &["action_382"]),
    ("input_frontend_right", "[383] Frontend Right", "Right", "Action 383. PC convention; not individually gameplay-verified.", &["action_383"]),
    ("input_frontend_rdown", "[384] Frontend Rdown", "Enter", "Action 384. PC convention; not individually gameplay-verified.", &["action_384"]),
    ("input_frontend_rup", "[385] Frontend Rup", "Ctrl", "Action 385. PC convention; not individually gameplay-verified.", &["action_385"]),
    ("input_frontend_rleft", "[386] Frontend Rleft", "Space", "Action 386. PC convention; not individually gameplay-verified.", &["action_386"]),
    ("input_frontend_rright", "[387] Frontend Rright", "Esc", "Action 387. PC convention; not individually gameplay-verified.", &["action_387"]),
    ("input_frontend_axis_x", "[388] Frontend Axis X", "Right, D, -Left, -A", "Action 388. PC convention; not individually gameplay-verified.", &["action_388"]),
    ("input_frontend_axis_y", "[389] Frontend Axis Y", "Down, S, -Up, -W", "Action 389. PC convention; not individually gameplay-verified.", &["action_389"]),
    ("input_frontend_scroll_axis_x", "[390] Frontend Scroll Axis X", "D, -A", "Action 390. PC convention; not individually gameplay-verified.", &["action_390"]),
    ("input_frontend_scroll_axis_y", "[391] Frontend Scroll Axis Y", "S, -W", "Action 391. PC convention; not individually gameplay-verified.", &["action_391"]),
    ("input_frontend_right_axis_x", "[392] Frontend Right Axis X", "Num6, -Num4", "Action 392. PC convention; not individually gameplay-verified.", &["action_392"]),
    ("input_frontend_right_axis_y", "[393] Frontend Right Axis Y", "Num5, -Num8", "Action 393. PC convention; not individually gameplay-verified.", &["action_393"]),
    ("input_frontend_pause", "[394] Frontend Pause", "Esc", "Action 394. PC convention; not individually gameplay-verified.", &["action_394"]),
    ("input_frontend_pause_alternate", "[395] Frontend Pause Alternate", "P", "Action 395. PC convention; not individually gameplay-verified.", &["action_395"]),
    ("input_frontend_accept", "[396] Frontend Accept", "Enter", "Action 396. PC convention; not individually gameplay-verified.", &["action_396"]),
    ("input_frontend_cancel", "[397] Frontend Cancel", "Esc", "Action 397. PC convention; not individually gameplay-verified.", &["action_397"]),
    ("input_frontend_x", "[398] Frontend X", "Space", "Action 398. PC convention; not individually gameplay-verified.", &["action_398"]),
    ("input_frontend_y", "[399] Frontend Y", "Tab", "Action 399. PC convention; not individually gameplay-verified.", &["action_399"]),
    ("input_frontend_lb", "[400] Frontend Lb", "Q", "Action 400. PC convention; not individually gameplay-verified.", &["action_400"]),
    ("input_frontend_rb", "[401] Frontend Rb", "E", "Action 401. PC convention; not individually gameplay-verified.", &["action_401"]),
    ("input_frontend_lt", "[402] Frontend Lt", "PageDown", "Action 402. PC convention; not individually gameplay-verified.", &["action_402"]),
    ("input_frontend_rt", "[403] Frontend Rt", "PageUp", "Action 403. PC convention; not individually gameplay-verified.", &["action_403"]),
    ("input_frontend_ls", "[404] Frontend Ls", "Z", "Action 404. PC convention; not individually gameplay-verified.", &["action_404"]),
    ("input_frontend_rs", "[405] Frontend Rs", "X", "Action 405. PC convention; not individually gameplay-verified.", &["action_405"]),
    ("input_frontend_leaderboard", "[406] Frontend Leaderboard", "Tab", "Action 406. PC convention; not individually gameplay-verified.", &["action_406"]),
    ("input_frontend_social_club", "[407] Frontend Social Club", "Home", "Action 407. PC convention; not individually gameplay-verified.", &["action_407"]),
    ("input_frontend_social_club_secondary", "[408] Frontend Social Club Secondary", "Home", "Action 408. PC convention; not individually gameplay-verified.", &["action_408"]),
    ("input_frontend_delete", "[409] Frontend Delete", "Delete", "Action 409. PC convention; not individually gameplay-verified.", &["action_409"]),
    ("input_frontend_endscreen_accept", "[410] Frontend Endscreen Accept", "Enter", "Action 410. PC convention; not individually gameplay-verified.", &["action_410"]),
    ("input_frontend_endscreen_expand", "[411] Frontend Endscreen Expand", "Tab", "Action 411. PC convention; not individually gameplay-verified.", &["action_411"]),
    ("input_frontend_select", "[412] Frontend Select", "Tab", "Action 412. PC convention; not individually gameplay-verified.", &["action_412"]),
    ("input_frontend_photo_mode", "[413] Frontend Photo Mode", "F12", "Action 413. PC convention; not individually gameplay-verified.", &["action_413"]),
    ("input_frontend_nav_up", "[414] Frontend Nav Up", "Up, W", "Action 414. PC convention; not individually gameplay-verified.", &["action_414"]),
    ("input_frontend_nav_down", "[415] Frontend Nav Down", "Down, S", "Action 415. PC convention; not individually gameplay-verified.", &["action_415"]),
    ("input_frontend_nav_left", "[416] Frontend Nav Left", "Left, A", "Action 416. PC convention; not individually gameplay-verified.", &["action_416"]),
    ("input_frontend_nav_right", "[417] Frontend Nav Right", "Right, D", "Action 417. PC convention; not individually gameplay-verified.", &["action_417"]),
    ("input_frontend_map_nav_up", "[418] Frontend Map Nav Up", "W, Up", "Action 418. PC convention; not individually gameplay-verified.", &["action_418"]),
    ("input_frontend_map_nav_down", "[419] Frontend Map Nav Down", "S, Down", "Action 419. PC convention; not individually gameplay-verified.", &["action_419"]),
    ("input_frontend_map_nav_left", "[420] Frontend Map Nav Left", "A, Left", "Action 420. PC convention; not individually gameplay-verified.", &["action_420"]),
    ("input_frontend_map_nav_right", "[421] Frontend Map Nav Right", "D, Right", "Action 421. PC convention; not individually gameplay-verified.", &["action_421"]),
    ("input_frontend_map_zoom", "[422] Frontend Map Zoom", "WheelUp, -WheelDown", "Action 422. PC convention; not individually gameplay-verified.", &["action_422"]),
    ("action_423", "[423] Unidentified action", "MouseY", "Action 423. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("action_424", "[424] Unidentified action", "MouseX", "Action 424. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012; independently editable.", &[]),
    ("input_game_menu_accept", "[425] Game Menu Accept", "Enter", "Action 425. PC convention; not individually gameplay-verified.", &["action_425"]),
    ("input_game_menu_cancel", "[426] Game Menu Cancel", "Esc", "Action 426. PC convention; not individually gameplay-verified.", &["action_426"]),
    ("input_game_menu_option", "[427] Game Menu Option", "Space", "Action 427. PC convention; not individually gameplay-verified.", &["action_427"]),
    ("input_game_menu_extra_option", "[428] Game Menu Extra Option", "F", "Action 428. PC convention; not individually gameplay-verified.", &["action_428"]),
    ("input_game_menu_up", "[429] Game Menu Up", "Up", "Action 429. PC convention; not individually gameplay-verified.", &["action_429"]),
    ("input_game_menu_down", "[430] Game Menu Down", "Down", "Action 430. PC convention; not individually gameplay-verified.", &["action_430"]),
    ("input_game_menu_left", "[431] Game Menu Left", "Left", "Action 431. PC convention; not individually gameplay-verified.", &["action_431"]),
    ("input_game_menu_right", "[432] Game Menu Right", "Right", "Action 432. PC convention; not individually gameplay-verified.", &["action_432"]),
    ("input_game_menu_tab_left", "[433] Game Menu Tab Left", "PageUp, Q", "Action 433. PC convention; not individually gameplay-verified.", &["action_433"]),
    ("input_game_menu_tab_right", "[434] Game Menu Tab Right", "E, PageDown", "Action 434. PC convention; not individually gameplay-verified.", &["action_434"]),
    ("input_game_menu_tab_left_secondary", "[435] Map Zoom Out / Secondary Left", "WheelDown", "Action 435. Native map zoom-out input; also used for secondary menu navigation.", &["action_435"]),
    ("input_game_menu_tab_right_secondary", "[436] Map Zoom In / Secondary Right", "WheelUp", "Action 436. Native map zoom-in input; also used for secondary menu navigation.", &["action_436"]),
    ("input_game_menu_scroll_forward", "[437] Game Menu Scroll Forward", "WheelUp", "Action 437. PC convention; not individually gameplay-verified.", &["action_437"]),
    ("input_game_menu_scroll_backward", "[438] Game Menu Scroll Backward", "WheelDown", "Action 438. PC convention; not individually gameplay-verified.", &["action_438"]),
    ("input_game_menu_stick_up", "[439] Game Menu Stick Up", "W", "Action 439. PC convention; not individually gameplay-verified.", &["action_439"]),
    ("input_game_menu_stick_down", "[440] Game Menu Stick Down", "S", "Action 440. PC convention; not individually gameplay-verified.", &["action_440"]),
    ("input_game_menu_stick_left", "[441] Game Menu Stick Left", "A", "Action 441. PC convention; not individually gameplay-verified.", &["action_441"]),
    ("input_game_menu_stick_right", "[442] Game Menu Stick Right", "D", "Action 442. PC convention; not individually gameplay-verified.", &["action_442"]),
    ("input_game_menu_right_stick_up", "[443] Game Menu Right Stick Up", "Num8", "Action 443. PC convention; not individually gameplay-verified.", &["action_443"]),
    ("input_game_menu_right_stick_down", "[444] Game Menu Right Stick Down", "Num5", "Action 444. PC convention; not individually gameplay-verified.", &["action_444"]),
    ("input_game_menu_right_stick_left", "[445] Game Menu Right Stick Left", "Num4", "Action 445. PC convention; not individually gameplay-verified.", &["action_445"]),
    ("input_game_menu_right_stick_right", "[446] Game Menu Right Stick Right", "Num6", "Action 446. PC convention; not individually gameplay-verified.", &["action_446"]),
    ("input_game_menu_ls", "[447] Game Menu Ls", "Ctrl", "Action 447. PC convention; not individually gameplay-verified.", &["action_447"]),
    ("input_game_menu_rs", "[448] Game Menu Rs", "Tab", "Action 448. PC convention; not individually gameplay-verified.", &["action_448"]),
    ("input_game_menu_right_axis_x", "[449] Game Menu Right Axis X", "Num6, -Num4", "Action 449. PC convention; not individually gameplay-verified.", &["action_449"]),
    ("input_game_menu_right_axis_y", "[450] Game Menu Right Axis Y", "WheelDown, -WheelUp", "Action 450. PC convention; not individually gameplay-verified.", &["action_450"]),
    ("input_game_menu_left_axis_x", "[451] Game Menu Left Axis X", "D, -A", "Action 451. PC convention; not individually gameplay-verified.", &["action_451"]),
    ("input_game_menu_left_axis_y", "[452] Game Menu Left Axis Y", "S, -W", "Action 452. PC convention; not individually gameplay-verified.", &["action_452"]),
    ("action_453", "[453] Unidentified action", "Q", "Action 453. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008, 0x3010; independently editable.", &[]),
    ("action_454", "[454] Unidentified action", "E", "Action 454. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b, 0x3010; independently editable.", &[]),
    ("action_455", "[455] Unidentified action", "V", "Action 455. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300e; independently editable.", &[]),
    ("action_456", "[456] Unidentified action", "Right", "Action 456. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_457", "[457] Unidentified action", "Left", "Action 457. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_458", "[458] Unidentified action", "Right", "Action 458. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_459", "[459] Unidentified action", "Left", "Action 459. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("input_quit", "[460] Quit", "Backspace, Esc", "Action 460. PC convention; not individually gameplay-verified.", &["action_460"]),
    ("input_document_page_next", "[461] Document Page Next", "Right", "Action 461. PC convention; not individually gameplay-verified.", &["action_461"]),
    ("input_document_page_prev", "[462] Document Page Prev", "Left", "Action 462. PC convention; not individually gameplay-verified.", &["action_462"]),
    ("input_document_scroll", "[463] Document Scroll", "WheelUp, -WheelDown", "Action 463. PC convention; not individually gameplay-verified.", &["action_463"]),
    ("input_document_scroll_up_only", "[464] Document Scroll Up Only", "WheelUp", "Action 464. PC convention; not individually gameplay-verified.", &["action_464"]),
    ("input_document_scroll_down_only", "[465] Document Scroll Down Only", "WheelDown", "Action 465. PC convention; not individually gameplay-verified.", &["action_465"]),
    ("input_prev_weapon", "[466] Prev Weapon", "WheelUp", "Action 466. PC convention; not individually gameplay-verified.", &["action_466"]),
    ("input_next_weapon", "[467] Next Weapon", "WheelDown", "Action 467. PC convention; not individually gameplay-verified.", &["action_467"]),
    ("input_sniper_zoom_in", "[468] Sniper Zoom In", "WheelUp", "Action 468. PC convention; not individually gameplay-verified.", &["action_468"]),
    ("input_sniper_zoom_out", "[469] Sniper Zoom Out", "WheelDown", "Action 469. PC convention; not individually gameplay-verified.", &["action_469"]),
    ("input_sniper_zoom_in_alternate", "[470] Sniper Zoom In Alternate", "WheelUp", "Action 470. PC convention; not individually gameplay-verified.", &["action_470"]),
    ("input_sniper_zoom_out_alternate", "[471] Sniper Zoom Out Alternate", "WheelDown", "Action 471. PC convention; not individually gameplay-verified.", &["action_471"]),
    ("input_replay_start_stop_recording", "[472] Replay Start Stop Recording", "F1", "Action 472. PC convention; not individually gameplay-verified.", &["action_472"]),
    ("input_replay_start_stop_recording_secondary", "[473] Replay Start Stop Recording Secondary", "F2", "Action 473. PC convention; not individually gameplay-verified.", &["action_473"]),
    ("input_replay_marker_delete", "[474] Replay Marker Delete", "DELETE", "Action 474. PC convention; not individually gameplay-verified.", &["action_474"]),
    ("input_replay_clip_delete", "[475] Replay Clip Delete", "DELETE", "Action 475. PC convention; not individually gameplay-verified.", &["action_475"]),
    ("input_replay_pause", "[476] Replay Pause", "Space", "Action 476. PC convention; not individually gameplay-verified.", &["action_476"]),
    ("input_replay_rewind", "[477] Replay Rewind", "Down", "Action 477. PC convention; not individually gameplay-verified.", &["action_477"]),
    ("input_replay_ffwd", "[478] Replay Ffwd", "Up", "Action 478. PC convention; not individually gameplay-verified.", &["action_478"]),
    ("input_replay_newmarker", "[479] Replay Newmarker", "M", "Action 479. PC convention; not individually gameplay-verified.", &["action_479"]),
    ("input_replay_record", "[480] Replay Record", "S", "Action 480. PC convention; not individually gameplay-verified.", &["action_480"]),
    ("input_replay_screenshot", "[481] Replay Screenshot", "U", "Action 481. PC convention; not individually gameplay-verified.", &["action_481"]),
    ("input_replay_hidehud", "[482] Replay Hidehud", "H", "Action 482. PC convention; not individually gameplay-verified.", &["action_482"]),
    ("input_replay_startpoint", "[483] Replay Startpoint", "B", "Action 483. PC convention; not individually gameplay-verified.", &["action_483"]),
    ("input_replay_endpoint", "[484] Replay Endpoint", "N", "Action 484. PC convention; not individually gameplay-verified.", &["action_484"]),
    ("input_replay_advance", "[485] Replay Advance", "Right", "Action 485. PC convention; not individually gameplay-verified.", &["action_485"]),
    ("input_replay_back", "[486] Replay Back", "Left", "Action 486. Replay back; runtime availability depends on the title context.", &["action_486"]),
    ("input_replay_tools", "[487] Replay Tools", "T", "Action 487. PC convention; not individually gameplay-verified.", &["action_487"]),
    ("input_replay_restart", "[488] Replay Restart", "R", "Action 488. PC convention; not individually gameplay-verified.", &["action_488"]),
    ("input_replay_showhotkey", "[489] Replay Showhotkey", "K", "Action 489. PC convention; not individually gameplay-verified.", &["action_489"]),
    ("input_replay_cyclemarkerleft", "[490] Replay Cyclemarkerleft", "LBracket", "Action 490. PC convention; not individually gameplay-verified.", &["action_490"]),
    ("input_replay_cyclemarkerright", "[491] Replay Cyclemarkerright", "RBracket", "Action 491. PC convention; not individually gameplay-verified.", &["action_491"]),
    ("input_replay_fovincrease", "[492] Replay Fovincrease", "NumAdd", "Action 492. PC convention; not individually gameplay-verified.", &["action_492"]),
    ("input_replay_fovdecrease", "[493] Replay Fovdecrease", "NumSubtract", "Action 493. PC convention; not individually gameplay-verified.", &["action_493"]),
    ("input_replay_cameraup", "[494] Replay Cameraup", "PageUp", "Action 494. PC convention; not individually gameplay-verified.", &["action_494"]),
    ("input_replay_cameradown", "[495] Replay Cameradown", "PageDown", "Action 495. PC convention; not individually gameplay-verified.", &["action_495"]),
    ("input_replay_save", "[496] Replay Save", "F5", "Action 496. PC convention; not individually gameplay-verified.", &["action_496"]),
    ("input_replay_toggletime", "[497] Replay Toggletime", "C", "Action 497. PC convention; not individually gameplay-verified.", &["action_497"]),
    ("input_replay_toggletips", "[498] Replay Toggletips", "V", "Action 498. PC convention; not individually gameplay-verified.", &["action_498"]),
    ("input_replay_preview", "[499] Replay Preview", "Space", "Action 499. PC convention; not individually gameplay-verified.", &["action_499"]),
    ("input_replay_toggle_timeline", "[500] Replay Toggle Timeline", "ESC", "Action 500. PC convention; not individually gameplay-verified.", &["action_500"]),
    ("input_replay_timeline_pickup_clip", "[501] Replay Timeline Pickup Clip", "X", "Action 501. PC convention; not individually gameplay-verified.", &["action_501"]),
    ("input_replay_timeline_duplicate_clip", "[502] Replay Timeline Duplicate Clip", "C", "Action 502. PC convention; not individually gameplay-verified.", &["action_502"]),
    ("input_replay_timeline_place_clip", "[503] Replay Timeline Place Clip", "V", "Action 503. PC convention; not individually gameplay-verified.", &["action_503"]),
    ("input_replay_ctrl", "[504] Replay Ctrl", "Ctrl", "Action 504. PC convention; not individually gameplay-verified.", &["action_504"]),
    ("input_replay_timeline_save", "[505] Replay Timeline Save", "F5", "Action 505. PC convention; not individually gameplay-verified.", &["action_505"]),
    ("input_replay_preview_audio", "[506] Replay Preview Audio", "Space", "Action 506. PC convention; not individually gameplay-verified.", &["action_506"]),
    ("input_replay_action_replay_start", "[507] Replay Action Replay Start", "F1", "Action 507. PC convention; not individually gameplay-verified.", &["action_507"]),
    ("input_replay_action_replay_cancel", "[508] Replay Action Replay Cancel", "F2", "Action 508. PC convention; not individually gameplay-verified.", &["action_508"]),
    ("input_replay_recording_start", "[509] Replay Recording Start", "F1", "Action 509. PC convention; not individually gameplay-verified.", &["action_509"]),
    ("input_replay_recording_stop", "[510] Replay Recording Stop", "F2", "Action 510. PC convention; not individually gameplay-verified.", &["action_510"]),
    ("input_replay_save_snapshot", "[511] Replay Save Snapshot", "F12", "Action 511. PC convention; not individually gameplay-verified.", &["action_511"]),
    ("input_veh_drive_look", "[512] Veh Drive Look", "MouseX", "Action 512. PC convention; not individually gameplay-verified.", &["action_512"]),
    ("input_veh_drive_look2", "[513] Veh Drive Look2", "MouseY", "Action 513. PC convention; not individually gameplay-verified.", &["action_513"]),
    ("input_veh_slowmo_ud", "[514] Veh Slowmo Ud", "Num5, -Num8", "Action 514. PC convention; not individually gameplay-verified.", &["action_514"]),
    ("input_veh_slowmo_up_only", "[515] Veh Slowmo Up Only", "Num8", "Action 515. PC convention; not individually gameplay-verified.", &["action_515"]),
    ("input_veh_slowmo_down_only", "[516] Veh Slowmo Down Only", "Num5", "Action 516. PC convention; not individually gameplay-verified.", &["action_516"]),
    ("action_517", "[517] Map Destination", "Mouse1", "Action 517. Native waypoint set/clear action; mouse click is dispatched after cursor coordinates are updated.", &[]),
    ("action_518", "[518] Unidentified action", "Backspace", "Action 518. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_519", "[519] Map Marker", "Mouse2", "Action 519. Native marker add/remove action; this is not frontend X or map POI 526.", &[]),
    ("action_520", "[520] Unidentified action", "F", "Action 520. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_521", "[521] Unidentified action", "Left", "Action 521. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_522", "[522] Unidentified action", "Right", "Action 522. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_523", "[523] Unidentified action", "Shift", "Action 523. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300a; independently editable.", &[]),
    ("input_map_menu_rs", "[524] Map Menu Right Stick", "R", "Action 524. Map and photo-mode right-stick action; its individual effects need gameplay verification.", &["action_524"]),
    ("action_525", "[525] Unidentified action", "V", "Action 525. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300e; independently editable.", &[]),
    ("input_map_poi", "[526] Map Poi", "E", "Action 526. PC convention; not individually gameplay-verified.", &["action_526"]),
    ("action_527", "[527] Unidentified action", "F", "Action 527. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("input_interact_lockon", "[528] Interact Lockon", "Mouse2", "Action 528. PC convention; not individually gameplay-verified.", &["action_528"]),
    ("action_529", "[529] Unidentified action", "none", "Action 529. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_530", "[530] Unidentified action", "none", "Action 530. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_531", "[531] Unidentified action", "Up", "Action 531. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3000; independently editable.", &[]),
    ("input_interact_lockon_neg", "[532] Interact Lockon Neg", "B", "Action 532. PC convention; not individually gameplay-verified.", &["action_532"]),
    ("input_interact_lockon_pos", "[533] Interact Lockon Pos", "R", "Action 533. PC convention; not individually gameplay-verified.", &["action_533"]),
    ("action_534", "[534] Unidentified action", "C", "Action 534. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300d; independently editable.", &[]),
    ("input_interact_lockon_pos_alternate", "[535] Interact Lockon Positive Alternate", "R", "Action 535. Alternate positive interaction; runtime availability depends on the title context.", &["action_535"]),
    ("input_interact_lockon_rob", "[536] Interact Lockon Rob", "F", "Action 536. PC convention; not individually gameplay-verified.", &["action_536"]),
    ("input_interact_lockon_y", "[537] Interact Lockon Y", "F", "Action 537. PC convention; not individually gameplay-verified.", &["action_537"]),
    ("input_interact_lockon_a", "[538] Interact Lockon A", "Space", "Action 538. PC convention; not individually gameplay-verified.", &["action_538"]),
    ("action_539", "[539] Unidentified action", "none", "Action 539. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_540", "[540] Unidentified action", "none", "Action 540. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("input_interact_neg", "[541] Interact Neg", "B", "Action 541. PC convention; not individually gameplay-verified.", &["action_541"]),
    ("input_interact_pos", "[542] Interact Pos", "R", "Action 542. PC convention; not individually gameplay-verified.", &["action_542"]),
    ("input_interact_option1", "[543] Interact Option1", "G", "Action 543. PC convention; not individually gameplay-verified.", &["action_543"]),
    ("input_interact_option2", "[544] Interact Option2", "H", "Action 544. PC convention; not individually gameplay-verified.", &["action_544"]),
    ("input_interact_lockon_track_animal", "[545] Interact Lockon Track Animal", "F", "Action 545. PC convention; not individually gameplay-verified.", &["action_545"]),
    ("input_interact_lockon_target_info", "[546] Interact Lockon Target Info", "Q", "Action 546. PC convention; not individually gameplay-verified.", &["action_546"]),
    ("input_interact_lockon_study_binoculars", "[547] Interact Lockon Study Binoculars", "Q", "Action 547. PC convention; not individually gameplay-verified.", &["action_547"]),
    ("input_interact_wild_animal", "[548] Interact Wild Animal", "G", "Action 548. PC convention; not individually gameplay-verified.", &["action_548"]),
    ("action_549", "[549] Unidentified action", "Q", "Action 549. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("input_emote_action", "[550] Emote Action", "Mouse1", "Action 550. PC convention; not individually gameplay-verified.", &["action_550"]),
    ("input_emote_taunt", "[551] Emote Taunt", "4", "Action 551. PC convention; not individually gameplay-verified.", &["action_551"]),
    ("input_emote_greet", "[552] Emote Greet", "2", "Action 552. PC convention; not individually gameplay-verified.", &["action_552"]),
    ("input_emote_comm", "[553] Emote Comm", "3", "Action 553. PC convention; not individually gameplay-verified.", &["action_553"]),
    ("input_emote_dance", "[554] Emote Dance", "1", "Action 554. PC convention; not individually gameplay-verified.", &["action_554"]),
    ("input_emote_twirl_gun_hold", "[555] Emote Twirl Gun Hold", "Mouse2", "Action 555. PC convention; not individually gameplay-verified.", &["action_555"]),
    ("input_emote_twirl_gun_var_a", "[556] Emote Twirl Gun Var A", "2", "Action 556. PC convention; not individually gameplay-verified.", &["action_556"]),
    ("input_emote_twirl_gun_var_b", "[557] Emote Twirl Gun Var B", "1", "Action 557. PC convention; not individually gameplay-verified.", &["action_557"]),
    ("input_emote_twirl_gun_var_c", "[558] Emote Twirl Gun Var C", "4", "Action 558. PC convention; not individually gameplay-verified.", &["action_558"]),
    ("input_emote_twirl_gun_var_d", "[559] Emote Twirl Gun Var D", "3", "Action 559. PC convention; not individually gameplay-verified.", &["action_559"]),
    ("input_quick_equip_item", "[560] Quick Equip Item", "Tab", "Action 560. PC convention; not individually gameplay-verified.", &["action_560"]),
    ("action_561", "[561] Unidentified action", "none", "Action 561. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_562", "[562] Unidentified action", "none", "Action 562. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("input_cursor_accept_double_click", "[563] Cursor Accept Double Click", "Mouse1", "Action 563. PC convention; not individually gameplay-verified.", &["action_563"]),
    ("input_cursor_accept_hold", "[564] Cursor Accept Hold", "Mouse1", "Action 564. PC convention; not individually gameplay-verified.", &["action_564"]),
    ("input_cursor_accept", "[565] Cursor Accept", "Mouse1", "Action 565. PC convention; not individually gameplay-verified.", &["action_565"]),
    ("input_cursor_cancel", "[566] Cursor Cancel", "Mouse2", "Action 566. PC convention; not individually gameplay-verified.", &["action_566"]),
    ("input_cursor_cancel_double_click", "[567] Cursor Cancel Double Click", "Mouse2", "Action 567. PC convention; not individually gameplay-verified.", &["action_567"]),
    ("input_cursor_cancel_hold", "[568] Cursor Cancel Hold", "Mouse2", "Action 568. PC convention; not individually gameplay-verified.", &["action_568"]),
    ("input_cursor_x", "[569] Cursor X", "MouseX", "Action 569. PC convention; not individually gameplay-verified.", &["action_569"]),
    ("input_cursor_y", "[570] Cursor Y", "MouseY", "Action 570. PC convention; not individually gameplay-verified.", &["action_570"]),
    ("input_cursor_scroll_up", "[571] Cursor Scroll Up", "WheelUp", "Action 571. PC convention; not individually gameplay-verified.", &["action_571"]),
    ("input_cursor_scroll_down", "[572] Cursor Scroll Down", "WheelDown", "Action 572. PC convention; not individually gameplay-verified.", &["action_572"]),
    ("input_cursor_scroll_click", "[573] Cursor Scroll Click", "Mouse3", "Action 573. PC convention; not individually gameplay-verified.", &["action_573"]),
    ("input_cursor_scroll_double_click", "[574] Cursor Scroll Double Click", "Mouse3", "Action 574. PC convention; not individually gameplay-verified.", &["action_574"]),
    ("input_cursor_scroll_hold", "[575] Cursor Scroll Hold", "Mouse3", "Action 575. PC convention; not individually gameplay-verified.", &["action_575"]),
    ("input_cursor_forward_click", "[576] Cursor Forward Click", "Mouse4", "Action 576. PC convention; not individually gameplay-verified.", &["action_576"]),
    ("input_cursor_forward_double_click", "[577] Cursor Forward Double Click", "Mouse4", "Action 577. PC convention; not individually gameplay-verified.", &["action_577"]),
    ("input_cursor_forward_hold", "[578] Cursor Forward Hold", "Mouse4", "Action 578. PC convention; not individually gameplay-verified.", &["action_578"]),
    ("input_cursor_backward_click", "[579] Cursor Backward Click", "Mouse5", "Action 579. PC convention; not individually gameplay-verified.", &["action_579"]),
    ("input_cursor_backward_double_click", "[580] Cursor Backward Double Click", "Mouse5", "Action 580. PC convention; not individually gameplay-verified.", &["action_580"]),
    ("input_cursor_backward_hold", "[581] Cursor Backward Hold", "Mouse5", "Action 581. PC convention; not individually gameplay-verified.", &["action_581"]),
    ("input_enter_cheat_code", "[582] Enter Cheat Code", "Grave", "Action 582. Entry binding only; text-entry support has not been verified.", &["action_582"]),
    ("input_mp_text_chat_all", "[583] Mp Text Chat All", "T", "Action 583. PC convention; not individually gameplay-verified.", &["action_583"]),
    ("input_mp_text_chat_team", "[584] Mp Text Chat Team", "Y", "Action 584. PC convention; not individually gameplay-verified.", &["action_584"]),
    ("input_mp_text_chat_friends", "[585] Mp Text Chat Friends", "U", "Action 585. PC convention; not individually gameplay-verified.", &["action_585"]),
    ("input_mp_text_chat_crew", "[586] Mp Text Chat Crew", "I", "Action 586. PC convention; not individually gameplay-verified.", &["action_586"]),
    ("input_push_to_talk", "[587] Push To Talk", "N", "Action 587. PC convention; not individually gameplay-verified.", &["action_587"]),
    ("input_drop", "[588] Drop", "R", "Action 588. PC convention; not individually gameplay-verified.", &["action_588"]),
    ("input_pickup_carriable", "[589] Pickup Carriable", "R", "Action 589. PC convention; not individually gameplay-verified.", &["action_589"]),
    ("input_pickup_carriable2", "[590] Pickup Carriable2", "R", "Action 590. PC convention; not individually gameplay-verified.", &["action_590"]),
    ("input_place_carriable_onto_parent", "[591] Place Carriable Onto Parent", "R", "Action 591. PC convention; not individually gameplay-verified.", &["action_591"]),
    ("input_pickup_carriable_from_parent", "[592] Pickup Carriable From Parent", "R", "Action 592. PC convention; not individually gameplay-verified.", &["action_592"]),
    ("input_mercy_kill", "[593] Mercy Kill", "R", "Action 593. PC convention; not individually gameplay-verified.", &["action_593"]),
    ("input_revive", "[594] Revive", "F", "Action 594. PC convention; not individually gameplay-verified.", &["action_594"]),
    ("input_hogtie", "[595] Hogtie", "F", "Action 595. PC convention; not individually gameplay-verified.", &["action_595"]),
    ("input_carriable_suicide", "[596] Carriable Suicide", "F", "Action 596. PC convention; not individually gameplay-verified.", &["action_596"]),
    ("input_carriable_break_free", "[597] Carriable Break Free", "R", "Action 597. PC convention; not individually gameplay-verified.", &["action_597"]),
    ("input_interact_hit_carriable", "[598] Interact Hit Carriable", "B", "Action 598. PC convention; not individually gameplay-verified.", &["action_598"]),
    ("input_loot", "[599] Loot", "F", "Action 599. PC convention; not individually gameplay-verified.", &["action_599"]),
    ("input_loot2", "[600] Loot2", "F", "Action 600. PC convention; not individually gameplay-verified.", &["action_600"]),
    ("input_loot3", "[601] Loot3", "R", "Action 601. PC convention; not individually gameplay-verified.", &["action_601"]),
    ("action_602", "[602] Unidentified action", "none", "Action 602. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("input_loot_alive_component", "[603] Loot Alive Component", "R", "Action 603. PC convention; not individually gameplay-verified.", &["action_603"]),
    ("input_feed_interact", "[604] Feed Interact", "F1", "Action 604. PC convention; not individually gameplay-verified.", &["action_604"]),
    ("input_shop_buy", "[605] Shop Buy", "F", "Action 605. PC convention; not individually gameplay-verified.", &["action_605"]),
    ("input_shop_sell", "[606] Shop Sell", "R", "Action 606. PC convention; not individually gameplay-verified.", &["action_606"]),
    ("input_shop_special", "[607] Shop Special", "F", "Action 607. PC convention; not individually gameplay-verified.", &["action_607"]),
    ("input_shop_bounty", "[608] Shop Bounty", "B", "Action 608. PC convention; not individually gameplay-verified.", &["action_608"]),
    ("input_shop_inspect", "[609] Shop Inspect", "F", "Action 609. PC convention; not individually gameplay-verified.", &["action_609"]),
    ("input_shop_change_currency", "[610] Shop Change Currency", "Shift", "Action 610. PC convention; not individually gameplay-verified.", &["action_610"]),
    ("input_quick_use_item", "[611] Quick Use Item", "I", "Action 611. PC convention; not individually gameplay-verified.", &["action_611"]),
    ("action_612", "[612] Unidentified action", "Left", "Action 612. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("input_prompt_page_next", "[613] Prompt Page Next", "Q", "Action 613. PC convention; not individually gameplay-verified.", &["action_613"]),
    ("action_614", "[614] Unidentified action", "C", "Action 614. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300d; independently editable.", &[]),
    ("input_frontend_touch_zoom_factor", "[615] Frontend Touch Zoom Factor", "none", "Action 615. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_615"]),
    ("input_frontend_touch_zoom_x", "[616] Frontend Touch Zoom X", "none", "Action 616. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_616"]),
    ("input_frontend_touch_zoom_y", "[617] Frontend Touch Zoom Y", "none", "Action 617. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_617"]),
    ("input_frontend_touch_drag_x", "[618] Frontend Touch Drag X", "none", "Action 618. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_618"]),
    ("input_frontend_touch_drag_y", "[619] Frontend Touch Drag Y", "none", "Action 619. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_619"]),
    ("input_frontend_touch_tap_x", "[620] Frontend Touch Tap X", "none", "Action 620. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_620"]),
    ("input_frontend_touch_tap_y", "[621] Frontend Touch Tap Y", "none", "Action 621. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_621"]),
    ("input_frontend_touch_double_tap_x", "[622] Frontend Touch Double Tap X", "none", "Action 622. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_622"]),
    ("input_frontend_touch_double_tap_y", "[623] Frontend Touch Double Tap Y", "none", "Action 623. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_623"]),
    ("input_frontend_touch_hold_x", "[624] Frontend Touch Hold X", "none", "Action 624. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_624"]),
    ("input_frontend_touch_hold_y", "[625] Frontend Touch Hold Y", "none", "Action 625. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_625"]),
    ("input_frontend_touch_swipe_up_x", "[626] Frontend Touch Swipe Up X", "none", "Action 626. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_626"]),
    ("input_frontend_touch_swipe_up_y", "[627] Frontend Touch Swipe Up Y", "none", "Action 627. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_627"]),
    ("input_frontend_touch_swipe_down_x", "[628] Frontend Touch Swipe Down X", "none", "Action 628. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_628"]),
    ("input_frontend_touch_swipe_down_y", "[629] Frontend Touch Swipe Down Y", "none", "Action 629. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_629"]),
    ("input_frontend_touch_swipe_left_x", "[630] Frontend Touch Swipe Left X", "none", "Action 630. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_630"]),
    ("input_frontend_touch_swipe_left_y", "[631] Frontend Touch Swipe Left Y", "none", "Action 631. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_631"]),
    ("input_frontend_touch_swipe_right_x", "[632] Frontend Touch Swipe Right X", "none", "Action 632. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_632"]),
    ("input_frontend_touch_swipe_right_y", "[633] Frontend Touch Swipe Right Y", "none", "Action 633. Host binding grammar has no multitouch contacts, gesture distance, or gesture-coordinate equivalent.", &["action_633"]),
    ("input_multiplayer_info_players", "[634] Multiplayer Info Players", "Alt", "Action 634. PC convention; not individually gameplay-verified.", &["action_634"]),
    ("input_multiplayer_dead_respawn", "[635] Multiplayer Dead Respawn", "Mouse1", "Action 635. PC convention; not individually gameplay-verified.", &["action_635"]),
    ("input_multiplayer_dead_switch_respawn", "[636] Multiplayer Dead Switch Respawn", "Ctrl", "Action 636. PC convention; not individually gameplay-verified.", &["action_636"]),
    ("input_multiplayer_race_respawn", "[637] Multiplayer Race Respawn", "E", "Action 637. PC convention; not individually gameplay-verified.", &["action_637"]),
    ("action_638", "[638] Unidentified action", "none", "Action 638. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("input_multiplayer_leaderboard_scroll_ud", "[639] Multiplayer Leaderboard Scroll Ud", "WheelUp, -WheelDown", "Action 639. PC convention; not individually gameplay-verified.", &["action_639"]),
    ("action_640", "[640] Unidentified action", "Q", "Action 640. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_641", "[641] Unidentified action", "Up", "Action 641. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3000; independently editable.", &[]),
    ("action_642", "[642] Unidentified action", "D, -A", "Action 642. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("action_643", "[643] Unidentified action", "S, -W", "Action 643. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_644", "[644] Unidentified action", "MouseX", "Action 644. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012; independently editable.", &[]),
    ("action_645", "[645] Unidentified action", "MouseY", "Action 645. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("action_646", "[646] Unidentified action", "Right", "Action 646. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_647", "[647] Unidentified action", "Left", "Action 647. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_648", "[648] Unidentified action", "Space", "Action 648. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_649", "[649] Unidentified action", "Space", "Action 649. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("input_minigame_quit", "[650] Minigame Quit", "Backspace, Esc", "Action 650. PC convention; not individually gameplay-verified.", &["action_650"]),
    ("action_651", "[651] Unidentified action", "R", "Action 651. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("input_minigame_fishing_reset_cast", "[652] Minigame Fishing Reset Cast", "E", "Action 652. PC convention; not individually gameplay-verified.", &["action_652"]),
    ("input_minigame_fishing_release_fish", "[653] Minigame Fishing Release Fish", "F", "Action 653. PC convention; not individually gameplay-verified.", &["action_653"]),
    ("input_minigame_fishing_keep_fish", "[654] Minigame Fishing Keep Fish", "E", "Action 654. PC convention; not individually gameplay-verified.", &["action_654"]),
    ("input_minigame_fishing_hook", "[655] Minigame Fishing Hook", "Mouse1", "Action 655. PC convention; not individually gameplay-verified.", &["action_655"]),
    ("input_minigame_fishing_left_axis_x", "[656] Minigame Fishing Left Axis X", "D, -A", "Action 656. PC convention; not individually gameplay-verified.", &["action_656"]),
    ("input_minigame_fishing_left_axis_y", "[657] Minigame Fishing Left Axis Y", "S, -W", "Action 657. PC convention; not individually gameplay-verified.", &["action_657"]),
    ("input_minigame_fishing_right_axis_x", "[658] Minigame Fishing Right Axis X", "D, -A", "Action 658. PC convention; not individually gameplay-verified.", &["action_658"]),
    ("input_minigame_fishing_right_axis_y", "[659] Minigame Fishing Right Axis Y", "S, -W", "Action 659. PC convention; not individually gameplay-verified.", &["action_659"]),
    ("action_660", "[660] Unidentified action", "MouseY", "Action 660. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("input_minigame_fishing_lean_left", "[661] Minigame Fishing Lean Left", "Q", "Action 661. PC convention; not individually gameplay-verified.", &["action_661"]),
    ("input_minigame_fishing_lean_right", "[662] Minigame Fishing Lean Right", "E", "Action 662. PC convention; not individually gameplay-verified.", &["action_662"]),
    ("input_minigame_fishing_quick_equip", "[663] Minigame Fishing Quick Equip", "E", "Action 663. PC convention; not individually gameplay-verified.", &["action_663"]),
    ("input_minigame_fishing_reel_speed_up", "[664] Minigame Fishing Reel Speed Up", "R", "Action 664. PC convention; not individually gameplay-verified.", &["action_664"]),
    ("input_minigame_fishing_reel_speed_down", "[665] Minigame Fishing Reel Speed Down", "F", "Action 665. PC convention; not individually gameplay-verified.", &["action_665"]),
    ("input_minigame_fishing_reel_speed_axis", "[666] Minigame Fishing Reel Speed Axis", "WheelUp, -WheelDown", "Action 666. PC convention; not individually gameplay-verified.", &["action_666"]),
    ("input_minigame_fishing_manual_reel_in", "[667] Minigame Fishing Manual Reel In", "Space", "Action 667. PC convention; not individually gameplay-verified.", &["action_667"]),
    ("input_minigame_fishing_manual_reel_out_modifer", "[668] Minigame Fishing Manual Reel Out Modifer", "Shift", "Action 668. PC convention; not individually gameplay-verified.", &["action_668"]),
    ("action_669", "[669] Unidentified action", "R", "Action 669. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_670", "[670] Unidentified action", "Space", "Action 670. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_671", "[671] Unidentified action", "Backspace", "Action 671. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_672", "[672] Unidentified action", "R", "Action 672. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_673", "[673] Unidentified action", "F", "Action 673. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_674", "[674] Unidentified action", "Esc", "Action 674. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300f; independently editable.", &[]),
    ("input_pc_free_look", "[675] Pc Free Look", "Alt, Mouse3", "Action 675. PC convention; not individually gameplay-verified.", &["action_675"]),
    ("input_frontend_keymapping_cancel", "[676] Frontend Keymapping Cancel", "Backspace", "Action 676. PC convention; not individually gameplay-verified.", &["action_676"]),
    ("action_677", "[677] Unidentified action", "F", "Action 677. Used by a context interaction prompt; individual interactions need gameplay verification.", &[]),
    ("action_678", "[678] Unidentified action", "Space", "Action 678. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_679", "[679] Unidentified action", "R", "Action 679. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_680", "[680] Unidentified action", "F", "Action 680. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_681", "[681] Unidentified action", "Space", "Action 681. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_682", "[682] Unidentified action", "Space", "Action 682. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_683", "[683] Unidentified action", "R", "Action 683. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_684", "[684] Unidentified action", "Mouse2", "Action 684. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_685", "[685] Unidentified action", "none", "Action 685. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_686", "[686] Unidentified action", "none", "Action 686. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_687", "[687] Unidentified action", "V", "Action 687. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300e; independently editable.", &[]),
    ("action_688", "[688] Unidentified action", "Space", "Action 688. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_689", "[689] Unidentified action", "Mouse1", "Action 689. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_690", "[690] Unidentified action", "Mouse2", "Action 690. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_691", "[691] Unidentified action", "Space", "Action 691. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_692", "[692] Unidentified action", "Q", "Action 692. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_693", "[693] Unidentified action", "Q", "Action 693. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_694", "[694] Unidentified action", "F", "Action 694. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_695", "[695] Unidentified action", "R", "Action 695. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_696", "[696] Unidentified action", "F", "Action 696. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("input_script_left_axis_x", "[697] Script Left Axis X", "D, -A", "Action 697. PC convention; not individually gameplay-verified.", &["action_697"]),
    ("input_script_left_axis_y", "[698] Script Left Axis Y", "S, -W", "Action 698. PC convention; not individually gameplay-verified.", &["action_698"]),
    ("input_script_right_axis_x", "[699] Script Right Axis X", "MouseX", "Action 699. PC convention; not individually gameplay-verified.", &["action_699"]),
    ("input_script_right_axis_y", "[700] Script Right Axis Y", "MouseY", "Action 700. PC convention; not individually gameplay-verified.", &["action_700"]),
    ("input_script_rup", "[701] Script Rup", "F", "Action 701. PC convention; not individually gameplay-verified.", &["action_701"]),
    ("input_script_rdown", "[702] Script Rdown", "Space", "Action 702. PC convention; not individually gameplay-verified.", &["action_702"]),
    ("input_script_rleft", "[703] Script Rleft", "R", "Action 703. PC convention; not individually gameplay-verified.", &["action_703"]),
    ("input_script_rright", "[704] Script Rright", "B", "Action 704. PC convention; not individually gameplay-verified.", &["action_704"]),
    ("input_script_lb", "[705] Script Lb", "Q", "Action 705. PC convention; not individually gameplay-verified.", &["action_705"]),
    ("input_script_rb", "[706] Script Rb", "E", "Action 706. PC convention; not individually gameplay-verified.", &["action_706"]),
    ("input_script_lt", "[707] Script Lt", "Mouse2", "Action 707. PC convention; not individually gameplay-verified.", &["action_707"]),
    ("input_script_rt", "[708] Script Rt", "Mouse1", "Action 708. PC convention; not individually gameplay-verified.", &["action_708"]),
    ("input_script_ls", "[709] Script Ls", "Shift", "Action 709. PC convention; not individually gameplay-verified.", &["action_709"]),
    ("input_script_rs", "[710] Script Rs", "Mouse3", "Action 710. PC convention; not individually gameplay-verified.", &["action_710"]),
    ("input_script_pad_up", "[711] Script Pad Up", "Up", "Action 711. PC convention; not individually gameplay-verified.", &["action_711"]),
    ("input_script_pad_down", "[712] Script Pad Down", "Down", "Action 712. PC convention; not individually gameplay-verified.", &["action_712"]),
    ("input_script_pad_left", "[713] Script Pad Left", "Left", "Action 713. PC convention; not individually gameplay-verified.", &["action_713"]),
    ("input_script_pad_right", "[714] Script Pad Right", "Right", "Action 714. PC convention; not individually gameplay-verified.", &["action_714"]),
    ("input_script_select", "[715] Script Select", "Tab", "Action 715. PC convention; not individually gameplay-verified.", &["action_715"]),
    ("input_scripted_fly_ud", "[716] Scripted Fly Ud", "S, -W", "Action 716. PC convention; not individually gameplay-verified.", &["action_716"]),
    ("input_scripted_fly_lr", "[717] Scripted Fly Lr", "D, -A", "Action 717. PC convention; not individually gameplay-verified.", &["action_717"]),
    ("input_scripted_fly_zup", "[718] Scripted Fly Zup", "Shift", "Action 718. PC convention; not individually gameplay-verified.", &["action_718"]),
    ("input_scripted_fly_zdown", "[719] Scripted Fly Zdown", "Ctrl", "Action 719. PC convention; not individually gameplay-verified.", &["action_719"]),
    ("action_720", "[720] Unidentified action", "Right", "Action 720. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_721", "[721] Unidentified action", "Q", "Action 721. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_722", "[722] Unidentified action", "Left", "Action 722. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_723", "[723] Unidentified action", "Right", "Action 723. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_724", "[724] Unidentified action", "Space", "Action 724. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_725", "[725] Unidentified action", "Mouse1", "Action 725. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_726", "[726] Unidentified action", "Mouse2", "Action 726. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_727", "[727] Unidentified action", "Shift", "Action 727. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300a; independently editable.", &[]),
    ("action_728", "[728] Unidentified action", "R", "Action 728. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_729", "[729] Unidentified action", "R", "Action 729. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_730", "[730] Unidentified action", "Shift", "Action 730. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300a; independently editable.", &[]),
    ("action_731", "[731] Unidentified action", "Mouse1", "Action 731. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_732", "[732] Unidentified action", "R", "Action 732. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_733", "[733] Unidentified action", "Tab", "Action 733. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_734", "[734] Unidentified action", "Backspace", "Action 734. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_735", "[735] Unidentified action", "Mouse2", "Action 735. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_736", "[736] Unidentified action", "Mouse1", "Action 736. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_737", "[737] Unidentified action", "Q", "Action 737. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_738", "[738] Unidentified action", "Tab", "Action 738. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_739", "[739] Unidentified action", "none", "Action 739. No registered action or default input source in the observed session; meaning unknown.", &[]),
    ("action_740", "[740] Unidentified action", "none", "Action 740. Native source(s) 0x6000, 0x6001 have no verified keyboard equivalent; meaning unknown.", &[]),
    ("action_741", "[741] Unidentified action", "none", "Action 741. Native source(s) 0x6000, 0x6001 have no verified keyboard equivalent; meaning unknown.", &[]),
    ("action_742", "[742] Unidentified action", "C", "Action 742. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300d; independently editable.", &[]),
    ("action_743", "[743] Unidentified action", "Mouse1", "Action 743. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_744", "[744] Unidentified action", "Mouse2", "Action 744. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_745", "[745] Unidentified action", "Mouse1", "Action 745. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_746", "[746] Unidentified action", "Tab", "Action 746. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_747", "[747] Unidentified action", "Tab", "Action 747. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_748", "[748] Unidentified action", "Space", "Action 748. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_749", "[749] Unidentified action", "Mouse2", "Action 749. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_750", "[750] Unidentified action", "Mouse1", "Action 750. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_751", "[751] Unidentified action", "MouseX", "Action 751. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012, 0x3010; independently editable.", &[]),
    ("action_752", "[752] Unidentified action", "MouseY", "Action 752. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013, 0x3011; independently editable.", &[]),
    ("action_753", "[753] Unidentified action", "Q", "Action 753. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_754", "[754] Unidentified action", "Tab", "Action 754. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_755", "[755] Unidentified action", "Q", "Action 755. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_756", "[756] Unidentified action", "Mouse2", "Action 756. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_757", "[757] Unidentified action", "Tab", "Action 757. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_758", "[758] Unidentified action", "D, -A", "Action 758. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("action_759", "[759] Unidentified action", "S, -W", "Action 759. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_760", "[760] Unidentified action", "Right", "Action 760. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_761", "[761] Unidentified action", "Space", "Action 761. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_762", "[762] Unidentified action", "R", "Action 762. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_763", "[763] Unidentified action", "F", "Action 763. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_764", "[764] Unidentified action", "Backspace", "Action 764. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_765", "[765] Unidentified action", "V", "Action 765. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300e; independently editable.", &[]),
    ("action_766", "[766] Unidentified action", "S, -W", "Action 766. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_767", "[767] Unidentified action", "D, -A", "Action 767. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("action_768", "[768] Unidentified action", "S, -W", "Action 768. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_769", "[769] Unidentified action", "Space", "Action 769. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_770", "[770] Unidentified action", "MouseX", "Action 770. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012; independently editable.", &[]),
    ("action_771", "[771] Unidentified action", "F", "Action 771. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_772", "[772] Unidentified action", "Mouse1", "Action 772. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_773", "[773] Unidentified action", "MouseX", "Action 773. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012; independently editable.", &[]),
    ("action_774", "[774] Unidentified action", "MouseY", "Action 774. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("action_775", "[775] Unidentified action", "Q", "Action 775. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_776", "[776] Unidentified action", "Mouse1", "Action 776. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_777", "[777] Unidentified action", "Mouse2", "Action 777. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_778", "[778] Unidentified action", "R", "Action 778. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_779", "[779] Unidentified action", "F", "Action 779. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_780", "[780] Unidentified action", "Space", "Action 780. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_781", "[781] Unidentified action", "Backspace", "Action 781. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_782", "[782] Unidentified action", "Space", "Action 782. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_783", "[783] Unidentified action", "Backspace", "Action 783. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_784", "[784] Unidentified action", "Backspace", "Action 784. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_785", "[785] Unidentified action", "Backspace", "Action 785. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_786", "[786] Unidentified action", "Space", "Action 786. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_787", "[787] Unidentified action", "Up", "Action 787. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3000; independently editable.", &[]),
    ("action_788", "[788] Unidentified action", "R", "Action 788. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_789", "[789] Unidentified action", "Shift", "Action 789. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300a; independently editable.", &[]),
    ("action_790", "[790] Unidentified action", "R", "Action 790. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_791", "[791] Unidentified action", "Left", "Action 791. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_792", "[792] Unidentified action", "Right", "Action 792. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_793", "[793] Unidentified action", "MouseX", "Action 793. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012; independently editable.", &[]),
    ("action_794", "[794] Unidentified action", "MouseX", "Action 794. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012; independently editable.", &[]),
    ("action_795", "[795] Unidentified action", "MouseY", "Action 795. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("action_796", "[796] Unidentified action", "MouseY", "Action 796. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("action_797", "[797] Unidentified action", "Space", "Action 797. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_798", "[798] Unidentified action", "C", "Action 798. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300d; independently editable.", &[]),
    ("action_799", "[799] Unidentified action", "Up", "Action 799. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3000; independently editable.", &[]),
    ("action_800", "[800] Unidentified action", "Down", "Action 800. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3002; independently editable.", &[]),
    ("action_801", "[801] Unidentified action", "C", "Action 801. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300d; independently editable.", &[]),
    ("action_802", "[802] Unidentified action", "Space", "Action 802. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_803", "[803] Unidentified action", "Left", "Action 803. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_804", "[804] Unidentified action", "Right", "Action 804. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_805", "[805] Unidentified action", "Up", "Action 805. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3000; independently editable.", &[]),
    ("action_806", "[806] Unidentified action", "Down", "Action 806. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3002; independently editable.", &[]),
    ("action_807", "[807] Unidentified action", "Shift", "Action 807. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300a; independently editable.", &[]),
    ("action_808", "[808] Unidentified action", "Space", "Action 808. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_809", "[809] Unidentified action", "CapsLock", "Action 809. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300a, 0x300d; independently editable.", &[]),
    ("action_810", "[810] Unidentified action", "V", "Action 810. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300e; independently editable.", &[]),
    ("action_811", "[811] Unidentified action", "Left", "Action 811. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_812", "[812] Unidentified action", "D, -A", "Action 812. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("action_813", "[813] Unidentified action", "S, -W", "Action 813. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_814", "[814] Unidentified action", "MouseX", "Action 814. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012; independently editable.", &[]),
    ("action_815", "[815] Unidentified action", "MouseY", "Action 815. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("action_816", "[816] Unidentified action", "R", "Action 816. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_817", "[817] Unidentified action", "Right", "Action 817. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("action_818", "[818] Unidentified action", "Mouse2", "Action 818. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_819", "[819] Unidentified action", "Mouse1", "Action 819. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_820", "[820] Unidentified action", "MouseY", "Action 820. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("action_821", "[821] Unidentified action", "MouseX", "Action 821. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012; independently editable.", &[]),
    ("action_822", "[822] Unidentified action", "S, -W", "Action 822. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_823", "[823] Unidentified action", "D, -A", "Action 823. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3010; independently editable.", &[]),
    ("action_824", "[824] Unidentified action", "C", "Action 824. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300d; independently editable.", &[]),
    ("action_825", "[825] Unidentified action", "Tab", "Action 825. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_826", "[826] Unidentified action", "Q", "Action 826. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_827", "[827] Unidentified action", "F", "Action 827. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_828", "[828] Unidentified action", "Tab", "Action 828. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_829", "[829] Unidentified action", "Q", "Action 829. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_830", "[830] Unidentified action", "V", "Action 830. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300e; independently editable.", &[]),
    ("action_831", "[831] Unidentified action", "F", "Action 831. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_832", "[832] Unidentified action", "Space", "Action 832. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_833", "[833] Unidentified action", "Backspace", "Action 833. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_834", "[834] Unidentified action", "Left", "Action 834. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_835", "[835] Unidentified action", "Left", "Action 835. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_836", "[836] Unidentified action", "R", "Action 836. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3007; independently editable.", &[]),
    ("action_837", "[837] Precision Aim Left", "X", "Action 837. Precision-aim left-direction action from the native mapping; exact effects need gameplay verification.", &[]),
    ("action_838", "[838] Unidentified action", "Space", "Action 838. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3006; independently editable.", &[]),
    ("action_839", "[839] Unidentified action", "Backspace", "Action 839. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_840", "[840] Unidentified action", "MouseX", "Action 840. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3012; independently editable.", &[]),
    ("action_841", "[841] Unidentified action", "MouseY", "Action 841. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3013; independently editable.", &[]),
    ("action_842", "[842] Unidentified action", "Tab", "Action 842. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_843", "[843] Unidentified action", "Tab", "Action 843. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("action_844", "[844] Unidentified action", "S, -W", "Action 844. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3011; independently editable.", &[]),
    ("action_845", "[845] Unidentified action", "F", "Action 845. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3004; independently editable.", &[]),
    ("action_846", "[846] Unidentified action", "Backspace", "Action 846. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3005; independently editable.", &[]),
    ("action_847", "[847] Unidentified action", "Mouse1", "Action 847. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300c; independently editable.", &[]),
    ("action_848", "[848] Unidentified action", "Mouse2", "Action 848. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3009; independently editable.", &[]),
    ("action_849", "[849] Unidentified action", "Left", "Action 849. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_850", "[850] Unidentified action", "Right", "Action 850. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3001; independently editable.", &[]),
    ("input_veh_headlight_next", "[851] Veh Headlight Next", "H", "Action 851. Headlight-cycle candidate from the title's input mapping; not yet gameplay-verified.", &["action_851"]),
    ("action_852", "[852] Unidentified action", "Left", "Action 852. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_853", "[853] Unidentified action", "Left", "Action 853. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3003; independently editable.", &[]),
    ("action_854", "[854] Unidentified action", "Q", "Action 854. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x300b; independently editable.", &[]),
    ("action_855", "[855] Unidentified action", "Tab", "Action 855. Meaning unverified. Suggested PC binding inferred from native input source(s) 0x3008; independently editable.", &[]),
    ("input_deprecated_above", "[856] Deprecated Above", "none", "Action 856. Deprecated enum boundary, not a gameplay action.", &["action_856"]),
    ("action_857", "[857] Unidentified action", "none", "Action 857. Enum boundary rejected by native action registration.", &[]),
];

pub(crate) const VEHICLE_MENU_INDEX: usize = CATALOG.len();

pub(crate) const EXTRA_CATALOG: &[(&str, &str)] = &[
    ("input_photo_mode", "F12"),
    ("action_hash_c294bf44", "Tab"),
    ("input_veh_open_vehicle_menu", "Z"),
    ("input_camera_back", "Backspace, Esc"),
    ("action_hash_0a1e5701", "Down, Num2"),
    ("action_hash_390937fc", "Right, Num6"),
    ("action_hash_914f6edd", "Up, Num8"),
    ("action_hash_a5fb9dc0", "Left, Num4"),
];

pub(crate) fn binding_default(index: usize) -> &'static str {
    if index == VEHICLE_MENU_INDEX { "Z" } else { CATALOG[index].2 }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Source {
    Key(u8),
    MouseX,
    MouseY,
    WheelUp,
    WheelDown,
}

impl Source {
    fn prompt_parameter(self) -> u32 {
        match self {
            Self::Key(1) => 0x1000,
            Self::Key(2) => 0x1001,
            Self::Key(4) => 0x1002,
            Self::Key(5) => 0x1003,
            Self::Key(6) => 0x1004,
            Self::Key(vk) => u32::from(vk),
            Self::MouseX => 0x100a,
            Self::MouseY => 0x100b,
            Self::WheelUp => 0x1008,
            Self::WheelDown => 0x1009,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Binding {
    pub name: String,
    pub sources: Vec<(f32, Source)>,
}

pub(crate) fn parse_sources(text: &str) -> Result<Vec<(f32, Source)>, String> {
    if matches!(text.trim().to_ascii_lowercase().as_str(), "none" | "unbound") {
        return Ok(Vec::new());
    }
    text.split(',').map(|part| {
        let part = part.trim();
        let (sign, token) = part.strip_prefix('-').map_or((1.0, part), |p| (-1.0, p));
        let source = match token.to_ascii_lowercase().as_str() {
            "mousex" => Source::MouseX,
            "mousey" => Source::MouseY,
            "wheelup" => Source::WheelUp,
            "wheeldown" => Source::WheelDown,
            _ => Source::Key(mouse::parse_vk(token).ok_or_else(|| format!("unknown input source: {token}"))?),
        };
        Ok((sign, source))
    }).collect()
}

pub(crate) fn build(entries: &HashMap<String, String>) -> Result<Vec<Binding>, String> {
    let mut bindings = Vec::new();
    for (name, value) in entries {
        if !name.starts_with("input_") && !name.starts_with("action_") {
            if ["format", "enabled", "sensitivity", "invert_y", "wheel_invert", "vehicle_auto_center", "profile"].contains(&name.as_str()) { continue; }
            return Err(format!("unknown controls.ini entry: {name}"));
        }
        if let Some(hex) = name.strip_prefix("action_hash_") {
            if hex.len() != 8 || u32::from_str_radix(hex, 16).is_err() { return Err(format!("invalid action hash: {name}")); }
        } else if let Some(number) = name.strip_prefix("action_") {
            let index = number.parse::<usize>().map_err(|_| format!("invalid action index: {name}"))?;
            if index >= ACTION_COUNT { return Err(format!("action index outside this build: {index}")); }
        }
        let sources = parse_sources(value).map_err(|e| format!("{name}: {e}"))?;
        bindings.push(Binding { name: name.clone(), sources });
    }
    bindings.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(bindings)
}

pub(crate) fn name_hash(name: &str) -> u32 {
    let mut h = 0u32;
    for c in name.bytes() {
        h = h.wrapping_add(u32::from(c.to_ascii_lowercase()));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

#[derive(Default)]
struct HostInput {
    held: Vec<KeyState>,
    pressed: Vec<KeyState>,
    key_presses: Vec<(KeyState, Instant)>,
    allowed: bool,
}
static HOST: Mutex<HostInput> = Mutex::new(HostInput { held: Vec::new(), pressed: Vec::new(), key_presses: Vec::new(), allowed: false });
static GESTURE_EPOCH: AtomicU64 = AtomicU64::new(0);

impl HostInput {
    fn publish_at(&mut self, keys: &[KeyState], allowed: bool, now: Instant) {
        if allowed {
            for key in keys {
                if !self.held.iter().any(|k| k.virtual_key == key.virtual_key) {
                    self.key_presses.push((*key, now));
                    if !self.pressed.iter().any(|k| k.virtual_key == key.virtual_key) { self.pressed.push(*key); }
                }
            }
            self.held.clear();
            self.held.extend_from_slice(keys);
        } else {
            self.held.clear();
            self.pressed.clear();
            self.key_presses.clear();
        }
        self.allowed = allowed;
    }
}

pub(super) fn publish(keys: &[KeyState], allowed: bool) {
    let mut host = HOST.lock().unwrap_or_else(|e| e.into_inner());
    if host.allowed && !allowed { GESTURE_EPOCH.fetch_add(1, Ordering::Release); }
    host.publish_at(keys, allowed, Instant::now());
}

pub(super) fn reset_gestures() {
    HOST.lock().unwrap_or_else(|e| e.into_inner()).publish_at(&[], false, Instant::now());
    GESTURE_EPOCH.fetch_add(1, Ordering::Release);
}

fn sample(host: &Mutex<HostInput>, keys: &mut Vec<KeyState>, presses: &mut Vec<(KeyState, Instant)>) -> Option<bool> {
    let mut h = match host.try_lock() {
        Ok(h) => h,
        Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return None, // Pending edges stay queued for the next tick.
    };
    keys.clear();
    keys.append(&mut h.pressed);
    for key in &h.held {
        if !keys.iter().any(|k| k.virtual_key == key.virtual_key) { keys.push(*key); }
    }
    presses.clear();
    std::mem::swap(presses, &mut h.key_presses);
    Some(h.allowed)
}

const SPRINT_DOUBLE_TAP: Duration = Duration::from_millis(300);

#[derive(Default)]
struct SprintGesture {
    last_press: Option<Instant>,
    latched: bool,
    moving: bool,
    sources: Vec<(f32, Source)>,
}

impl SprintGesture {
    fn update(&mut self, sources: &[(f32, Source)], presses: &[(KeyState, Instant)], moving: bool, enabled: bool) -> bool {
        if !enabled || sources.is_empty() {
            *self = Self::default();
            return false;
        }
        if self.sources != sources {
            *self = Self { sources: sources.to_vec(), ..Self::default() };
        }
        if self.moving && !moving {
            self.latched = false;
            self.last_press = None;
        }
        self.moving = moving;
        for &(key, at) in presses {
            let sprint = sources.iter().any(|&(sign, source)| sign > 0.0 && match source {
                Source::Key(vk) => mouse::bound_vk_held(&[key], 0, vk),
                _ => false,
            });
            if !sprint { continue; }
            if self.latched {
                self.latched = false;
                self.last_press = None;
            } else if self.last_press.is_some_and(|last| at.saturating_duration_since(last) <= SPRINT_DOUBLE_TAP) {
                self.latched = true;
                self.last_press = None;
            } else {
                self.last_press = Some(at);
            }
        }
        self.latched
    }
}

fn source_value(source: Source, keys: &[KeyState], buttons: u32, dx: f32, dy: f32, wheel: i32) -> f32 {
    match source {
        Source::Key(vk) => if mouse::bound_vk_held(keys, buttons, vk) { 1.0 } else { 0.0 },
        Source::MouseX => dx,
        Source::MouseY => dy,
        Source::WheelUp => if wheel > 0 { 1.0 } else { 0.0 },
        Source::WheelDown => if wheel < 0 { 1.0 } else { 0.0 },
    }
}

fn evaluate(binding: &Binding, keys: &[KeyState], buttons: u32, dx: f32, dy: f32, wheel: i32) -> f32 {
    let mut positive = 0.0f32;
    let mut negative = 0.0f32;
    for &(sign, source) in &binding.sources {
        let value = source_value(source, keys, buttons, dx, dy, wheel) * sign;
        positive = positive.max(value);
        negative = negative.min(value);
    }
    (positive + negative).clamp(-1.0, 1.0)
}

const ACTION_COUNT: usize = 858;
const ACTION_HASHES: usize = 0x0619_1240;
const UPDATE_CALL: usize = 0x041c_b928;
const UPDATE_TARGET: usize = 0x041c_b9e0;
const SET_ACTION: usize = 0x04be_3840;
const CONTEXT_TOP: usize = 0x041c_b7a0;
const CONTEXT_SLOTS: usize = 0x0ab7_8814;
const CONTEXT_USER: usize = 0x0ab7_a315;
/// A meditation focus axis: the mouse position plus the bound keys' value, in [-1, 1].
fn meditation_axis(position: f32, keys: f32) -> f32 { (position + keys).clamp(-1.0, 1.0) }

#[test]
fn meditation_keys_turn_focus_with_or_without_the_mouse() {
    assert_eq!(meditation_axis(0.0, 1.0), 1.0);
    assert_eq!(meditation_axis(0.0, -1.0), -1.0);
    assert_eq!(meditation_axis(0.4, 0.0), 0.4);
    assert_eq!(meditation_axis(0.6, 1.0), 1.0);
    assert!((meditation_axis(0.6, -1.0) + 0.4).abs() < 1e-6);
    assert_eq!(meditation_axis(-0.9, -1.0), -1.0);
}

/// A timed interaction's actions, on top of what the bindings gave: the mouse position and
/// the bound keys act together on the two move axes (65, 66), and the left button or the
/// bound key holds the context action (153). The keys keep working for its whole length.
fn timed_actions(current: &mut ActionValues, hashes: &[u32], position: (f32, f32), left: bool) {
    for (index, position) in [(65, position.0), (66, position.1)] {
        let keys = current.get(&hashes[index]).copied().unwrap_or(0.0);
        current.insert(hashes[index], meditation_axis(position, keys));
    }
    let key = current.get(&hashes[153]).copied().unwrap_or(0.0);
    current.insert(hashes[153], if left { 1.0 } else { key });
}

#[test]
fn a_timed_interaction_adds_the_mouse_to_the_bound_keys() {
    let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
    let value = |current: &ActionValues, index: usize| current.get(&hashes[index]).copied();
    // Keys held and the mouse at rest: the keys' values go through, the context action included.
    let mut current = ActionValues(Vec::new());
    for (index, keys) in [(65, -1.0), (66, 1.0), (153, 1.0)] { current.insert(hashes[index], keys); }
    timed_actions(&mut current, &hashes, (0.0, 0.0), false);
    assert_eq!([65, 66, 153].map(|index| value(&current, index)), [Some(-1.0), Some(1.0), Some(1.0)]);
    // The mouse alone, as before: its position and the left button.
    let mut current = ActionValues(Vec::new());
    timed_actions(&mut current, &hashes, (0.25, -0.5), true);
    assert_eq!([65, 66, 153].map(|index| value(&current, index)), [Some(0.25), Some(-0.5), Some(1.0)]);
    // Both: each axis is the sum, limited to -1 to 1; either the button or the key holds the action.
    let mut current = ActionValues(Vec::new());
    for (index, keys) in [(65, 1.0), (66, -1.0), (153, 1.0)] { current.insert(hashes[index], keys); }
    timed_actions(&mut current, &hashes, (0.5, 0.75), true);
    assert_eq!(value(&current, 65), Some(1.0));
    assert!((value(&current, 66).unwrap() + 0.25).abs() < 1e-6);
    assert_eq!(value(&current, 153), Some(1.0));
    // Nothing held: the three actions are written as released, so a release reaches the title.
    let mut current = ActionValues(Vec::new());
    timed_actions(&mut current, &hashes, (0.0, 0.0), false);
    assert_eq!([65, 66, 153].map(|index| value(&current, index)), [Some(0.0), Some(0.0), Some(0.0)]);
}

static FOCUS_HELD: AtomicBool = AtomicBool::new(false);
pub(super) fn focus_held() -> bool { FOCUS_HELD.load(Ordering::Acquire) }
static GYM_CONTEXT_AT: AtomicU64 = AtomicU64::new(0);
static ORDER_CONTEXT_AT: AtomicU64 = AtomicU64::new(0);
static BROWSE_CONTEXT_AT: AtomicU64 = AtomicU64::new(0);
static MOSQUITO_CONTEXT_AT: AtomicU64 = AtomicU64::new(0);
static DRONE_CONTEXT_AT: AtomicU64 = AtomicU64::new(0);
static CAMERA_VIEW_CONTEXT_AT: AtomicU64 = AtomicU64::new(0);
static ACTIVE_TV_GAME: AtomicU8 = AtomicU8::new(0);
static NEW_VIDEO_GAME_ACTIVE: AtomicBool = AtomicBool::new(false);
static NEW_VIDEO_GAME_MENU_ACTIVE: AtomicBool = AtomicBool::new(false);
static THIRD_VIDEO_GAME_ACTIVE: AtomicBool = AtomicBool::new(false);
static PHONE_QE_CONTEXT_AT: AtomicU64 = AtomicU64::new(0);
static MENU_QEF_CONTEXT_AT: AtomicU64 = AtomicU64::new(0);
static CONTEXT_R_CONTEXT_AT: AtomicU64 = AtomicU64::new(0);
static SERVE_CONTEXT_AT: AtomicU64 = AtomicU64::new(0);
static SERVE_ACTIVE: AtomicBool = AtomicBool::new(false);
static CONTEXT_R_ACTIVE: AtomicBool = AtomicBool::new(false);
static LIST_CONFIRM_BLOCKED: AtomicBool = AtomicBool::new(false);
static TRUNK_CANCEL_BLOCKED: AtomicBool = AtomicBool::new(false);
static SHOP_RETURN_CONTEXT_ACTIVE: AtomicBool = AtomicBool::new(false);
static SHOP_UNLOAD_ACTIVE: AtomicBool = AtomicBool::new(false);
static MENU_QEF_ACTIVE: AtomicBool = AtomicBool::new(false);
static PHONE_QE_ACTIVE: AtomicBool = AtomicBool::new(false);
static PHONE_AMOUNT_ACTIVE: AtomicBool = AtomicBool::new(false);
static AI_SCAN_ACTIVE: AtomicBool = AtomicBool::new(false);
static FOURTH_VIDEO_GAME_ACTIVE: AtomicBool = AtomicBool::new(false);
static THIRD_VIDEO_GAME_MENU_ACTIVE: AtomicBool = AtomicBool::new(false);
static ARCADE_SELECTION_ACTIVE: AtomicBool = AtomicBool::new(false);
static MENU_SCROLL_ACTIVE: AtomicBool = AtomicBool::new(false);
static TWIN_SHOOTER_ACTIVE: AtomicBool = AtomicBool::new(false);
static NEW_GAME_AIM_X: AtomicU32 = AtomicU32::new(0.25f32.to_bits());
static NEW_GAME_AIM_Y: AtomicU32 = AtomicU32::new(0.0f32.to_bits());
static VIDEO_GAME_ACTIVE: AtomicBool = AtomicBool::new(false);
static VIDEO_GAME_MENU_ACTIVE: AtomicBool = AtomicBool::new(false);
static MOSQUITO_ACTIVE: AtomicBool = AtomicBool::new(false);
static MOSQUITO_X: AtomicU32 = AtomicU32::new(0);
static MOSQUITO_Y: AtomicU32 = AtomicU32::new(0);
static MOSQUITO_MOTION_AT: AtomicU64 = AtomicU64::new(0);
static GYM_LEFT: AtomicU64 = AtomicU64::new(0);
static GYM_RIGHT: AtomicU64 = AtomicU64::new(0);

unsafe extern "C" fn scene_context(regs: *mut larp_loader::callhook::Regs) {
    // SAFETY: the call hook passes its saved register frame.
    let target = match unsafe { (*regs).r8 as u32 } {
        0x27d8_df74 => &GYM_CONTEXT_AT,
        0xcd12_9902 => &ORDER_CONTEXT_AT,
        0x0879_24b0 => &BROWSE_CONTEXT_AT,
        0x8109_6616 => &MOSQUITO_CONTEXT_AT,
        0xb79e_b3b1 => &DRONE_CONTEXT_AT,
        0x4f7f_8071 => &CAMERA_VIEW_CONTEXT_AT,
        0x947a_35e5 | 0x929e_0a34 => { ACTIVE_TV_GAME.store(1, Ordering::Release); return; }
        0xc8a2_cac4 | 0xb8a7_0c2e | 0xa21d_5243 => { ACTIVE_TV_GAME.store(2, Ordering::Release); return; }
        0xdd4d_bd7a | 0x7fb8_07a3 => { ACTIVE_TV_GAME.store(3, Ordering::Release); return; }
        0xdd1e_5fa9 => { ACTIVE_TV_GAME.store(4, Ordering::Release); return; }
        _ => return,
    };
    target.store(super::now().saturating_add(1), Ordering::Release);
}

pub(super) fn gym_active(now: u64) -> bool {
    let at = GYM_CONTEXT_AT.load(Ordering::Acquire);
    at != 0 && now.saturating_sub(at - 1) <= 250_000
}

fn order_active(now: u64) -> bool {
    let at = ORDER_CONTEXT_AT.load(Ordering::Acquire);
    at != 0 && now.saturating_sub(at - 1) <= 250_000
}

fn browse_active(now: u64) -> bool {
    let at = BROWSE_CONTEXT_AT.load(Ordering::Acquire);
    at != 0 && now.saturating_sub(at - 1) <= 250_000
}

fn gym_release(state: &AtomicU64, active: bool, held: bool, now: u64) -> f32 {
    if !active { state.store(0, Ordering::Relaxed); return 0.0; }
    if held { state.store(u64::MAX, Ordering::Relaxed); return 1.0; }
    loop {
        let current = state.load(Ordering::Relaxed);
        if current == 0 { return 0.0; }
        if current == u64::MAX {
            if state.compare_exchange(current, now.saturating_add(1), Ordering::Relaxed, Ordering::Relaxed).is_err() { continue; }
            return 1.0;
        }
        return (1.0 - now.saturating_sub(current - 1) as f32 / 350_000.0).clamp(0.0, 1.0);
    }
}

fn gym_values(bindings: &[Binding], hashes: &[u32], keys: &[KeyState], buttons: u32, active: bool, now: u64) -> [f32; 2] {
    [(151, 0x02, &GYM_LEFT), (152, 0x01, &GYM_RIGHT)].map(|(index, vk, state)| {
        let bound = target_binding(bindings, hashes, index).is_some_and(|binding| binding.sources.contains(&(1.0, Source::Key(vk))));
        gym_release(state, active && bound, mouse::bound_vk_held(keys, buttons, vk), now)
    })
}

fn gym_action_buttons(hash: u32, hashes: &[u32], buttons: u32, active: bool) -> u32 {
    if active && Some(hash) == hashes.get(151).copied() { buttons & !mouse::MB_RIGHT }
    else if active && Some(hash) == hashes.get(152).copied() { buttons & !mouse::MB_LEFT }
    else { buttons }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
enum Scene { #[default] Normal, Photo, Document, Phone, VehicleAudio, PhotoDialog, FrontendDialog, Radar, VehicleRegistration, LadderRepair, OnFootShop, GymMenu, GymWorkout, OrderMenu, Fishing, PaperInspect, GrappleCounter, Meditation, Browse, Drone, Nightclub, BombPlacement, SelectionMenu, Bed, Alarm, Television, TelevisionView, Wardrobe }

/// The `controls.ini` prefix of each scene's overrides (`<prefix>_input_<name>`,
/// `<prefix>_action_<n>`): read by [`scene_bindings`] and checked by
/// `mouse::validate_actions` from this one table, so a new scene cannot be read
/// without being validated. Every scene but [`Scene::Normal`] has one.
const SCENE_PREFIXES: [(Scene, &str); 27] = [
    (Scene::Photo, "photo"), (Scene::Document, "document"), (Scene::Phone, "phone"),
    (Scene::VehicleAudio, "vehicle_audio"), (Scene::PhotoDialog, "photo_dialog"),
    (Scene::FrontendDialog, "frontend_dialog"), (Scene::Radar, "radar"),
    (Scene::VehicleRegistration, "vehicle_registration"), (Scene::LadderRepair, "ladder_repair"),
    (Scene::OnFootShop, "onfoot_shop"), (Scene::GymMenu, "gym_menu"), (Scene::GymWorkout, "gym_workout"),
    (Scene::OrderMenu, "order_menu"), (Scene::Fishing, "fishing"), (Scene::PaperInspect, "paper_inspect"),
    (Scene::GrappleCounter, "grapple_counter"), (Scene::Meditation, "meditation"), (Scene::Browse, "browse"),
    (Scene::Drone, "drone"), (Scene::Nightclub, "nightclub"),
    (Scene::BombPlacement, "bomb_placement"), (Scene::SelectionMenu, "selection_menu"),
    (Scene::Bed, "bed"), (Scene::Alarm, "alarm"), (Scene::Television, "television"),
    (Scene::TelevisionView, "television_view"), (Scene::Wardrobe, "wardrobe"),
];

fn scene_prefix(scene: Scene) -> Option<&'static str> {
    SCENE_PREFIXES.iter().find(|&&(s, _)| s == scene).map(|&(_, prefix)| prefix)
}

/// Whether `name` is a scene override that [`scene_bindings`] parses.
pub(super) fn is_scene_binding(name: &str) -> bool {
    SCENE_PREFIXES.iter().any(|&(_, prefix)| name.strip_prefix(prefix).and_then(|rest| rest.strip_prefix('_'))
        .is_some_and(|rest| rest.starts_with("input_") || rest.starts_with("action_")))
}

#[test]
fn every_scene_but_normal_has_a_validated_prefix() {
    // One entry per scene after `Normal`, each scene once.
    assert_eq!(SCENE_PREFIXES.len(), Scene::Wardrobe as usize);
    for (n, &(scene, prefix)) in SCENE_PREFIXES.iter().enumerate() {
        assert_ne!(scene, Scene::Normal);
        assert!(SCENE_PREFIXES[..n].iter().all(|&(other, _)| other != scene), "{scene:?} listed twice");
        assert_eq!(scene_prefix(scene), Some(prefix));
        assert!(is_scene_binding(&format!("{prefix}_action_426")), "{prefix}");
        assert!(is_scene_binding(&format!("{prefix}_input_jump")), "{prefix}");
    }
    assert!(scene_prefix(Scene::Normal).is_none());
    assert!(!is_scene_binding("input_jump"));
    assert!(!is_scene_binding("nightclubber_action_1"));
}

static CURRENT_SCENE: AtomicU8 = AtomicU8::new(Scene::Normal as u8);
static POOL_AIMING: AtomicBool = AtomicBool::new(false);
static POOL_PLACING: AtomicBool = AtomicBool::new(false);
pub(super) fn pool_placing() -> bool { POOL_PLACING.load(Ordering::Acquire) }
pub(super) fn pool_aiming() -> bool { POOL_AIMING.load(Ordering::Acquire) }

static PUZZLE_MODE: AtomicU8 = AtomicU8::new(0);
static PUZZLE_CONTEXT: AtomicU32 = AtomicU32::new(0);
static PUZZLE_EPOCH: AtomicU64 = AtomicU64::new(0);

pub(super) fn puzzle_mode() -> mouse::PuzzleMode {
    match PUZZLE_MODE.load(Ordering::Acquire) {
        1 => mouse::PuzzleMode::Left,
        2 => mouse::PuzzleMode::Right,
        3 => mouse::PuzzleMode::Both,
        4 => mouse::PuzzleMode::RightMotion,
        _ => mouse::PuzzleMode::None,
    }
}

pub(super) fn puzzle_epoch() -> u64 { PUZZLE_EPOCH.load(Ordering::Acquire) }

fn set_puzzle_mode(mode: mouse::PuzzleMode, context: u32) {
    if mode == mouse::PuzzleMode::None { larp_game::prompts::minigame_trigger_prompt(false); }
    let stick_mask = match mode {
        mouse::PuzzleMode::Left => 1,
        mouse::PuzzleMode::Right | mouse::PuzzleMode::RightMotion => 2,
        mouse::PuzzleMode::Both => 3,
        mouse::PuzzleMode::None => 0,
    };
    larp_game::prompts::puzzle_stick_prompt(stick_mask);
    let previous_context = PUZZLE_CONTEXT.swap(context, Ordering::AcqRel);
    if PUZZLE_MODE.swap(mode as u8, Ordering::AcqRel) != mode as u8 || previous_context != context {
        PUZZLE_EPOCH.fetch_add(1, Ordering::Release);
        mouse::reset_puzzle_motion();
        crate::mousehook::clear_motion();
    }
}

fn puzzle_from_contexts(contexts: &[u32]) -> mouse::PuzzleMode {
    // These contexts contain the corresponding stick-axis actions in the title's input map.
    if contexts.iter().any(|h| [0xd8f9_e406, 0x6603_ad5f].contains(h)) { mouse::PuzzleMode::Both }
    else if contexts.iter().any(|h| [0xe6d4_4067, 0xa123_9f2b, 0xec65_8ed7].contains(h)) { mouse::PuzzleMode::Left }
    else if contexts.contains(&0xf4fd_c93b) { mouse::PuzzleMode::Right }
    else if contexts.iter().any(|h| [0x479a_57fa, 0x1a77_3cee, 0x243f_5354, 0x2374_45ed].contains(h)) { mouse::PuzzleMode::RightMotion }
    else { mouse::PuzzleMode::None }
}

#[cfg(test)]
#[test]
fn puzzle_contexts_select_the_correct_sticks_without_claiming_other_scenes() {
    use mouse::PuzzleMode::{Both, Left, None, Right, RightMotion};
    assert_eq!(puzzle_from_contexts(&[name_hash("OnFoot")]), None);
    assert_eq!(puzzle_from_contexts(&[name_hash("OnFoot"), name_hash("MinigameFishing")]), None);
    for hash in [0xe6d4_4067, 0xa123_9f2b, 0xec65_8ed7] {
        assert_eq!(puzzle_from_contexts(&[name_hash("OnFoot"), hash]), Left);
    }
    assert_eq!(puzzle_from_contexts(&[0xf4fd_c93b]), Right);
    for hash in [0xd8f9_e406, 0x6603_ad5f] {
        assert_eq!(puzzle_from_contexts(&[hash]), Both);
    }
    for hash in [0x479a_57fa, 0x1a77_3cee, 0x243f_5354, 0x2374_45ed] {
        assert_eq!(puzzle_from_contexts(&[hash]), RightMotion);
    }
    assert!(puzzle_action(Both, 0xf742_c141));
    assert!(puzzle_action(Both, 0xbd20_44f6));
    assert!(!puzzle_action(None, 0xf742_c141));
    assert!(!puzzle_action(Left, 0xbd20_44f6));
}

fn puzzle_action(mode: mouse::PuzzleMode, hash: u32) -> bool {
    match mode {
        mouse::PuzzleMode::None => false,
        mouse::PuzzleMode::Left => [0x91b5_2a34, 0x2732_ade4, 0xf742_c141, 0xd155_cccb, 0x1f8e_ef84, 0x5418_d8ab, 0xb291_5fe0, 0x597c_337f].contains(&hash),
        mouse::PuzzleMode::Right => [0x8ca2_e22a, 0xbba2_a415].contains(&hash),
        mouse::PuzzleMode::Both => [0xf742_c141, 0xd155_cccb, 0xbd20_44f6, 0x1aaa_e62a, 0x69b1_0623, 0x09bf_4645, 0x4fd4_e558, 0x95f2_f193, 0x64d0_4418, 0xb291_5fe0, 0x597c_337f, 0x1f8e_ef84, 0x5418_d8ab, 0xa6b7_69e9, 0x27a5_ebc0].contains(&hash),
        mouse::PuzzleMode::RightMotion => [0xbd20_44f6, 0x1aaa_e62a, 0x39ce_21f8, 0x4b91_c57f, 0xa6b7_69e9, 0x27a5_ebc0].contains(&hash),
    }
}

pub(super) fn radar_active() -> bool { CURRENT_SCENE.load(Ordering::Acquire) == Scene::Radar as u8 }

pub(super) fn fishing_active() -> bool { CURRENT_SCENE.load(Ordering::Acquire) == Scene::Fishing as u8 }

pub(super) fn mosquito_active() -> bool { MOSQUITO_ACTIVE.load(Ordering::Acquire) }

pub(super) fn video_game_active() -> bool { VIDEO_GAME_ACTIVE.load(Ordering::Acquire) }

pub(super) fn new_video_game_active() -> bool { NEW_VIDEO_GAME_ACTIVE.load(Ordering::Acquire) }

pub(super) fn third_video_game_active() -> bool { THIRD_VIDEO_GAME_ACTIVE.load(Ordering::Acquire) }

pub(super) fn fourth_video_game_active() -> bool { FOURTH_VIDEO_GAME_ACTIVE.load(Ordering::Acquire) }

pub(super) fn phone_qe_active() -> bool { PHONE_QE_ACTIVE.load(Ordering::Acquire) }
pub(super) fn phone_amount_active() -> bool { PHONE_AMOUNT_ACTIVE.load(Ordering::Acquire) }
pub(super) fn ai_scan_active() -> bool { AI_SCAN_ACTIVE.load(Ordering::Acquire) }

pub(super) fn menu_qef_active() -> bool { MENU_QEF_ACTIVE.load(Ordering::Acquire) }

pub(super) fn context_r_active() -> bool { CONTEXT_R_ACTIVE.load(Ordering::Acquire) }

pub(super) fn list_confirm_blocked() -> bool { LIST_CONFIRM_BLOCKED.load(Ordering::Acquire) }

pub(super) fn trunk_cancel_blocked() -> bool { TRUNK_CANCEL_BLOCKED.load(Ordering::Acquire) }

pub(super) fn shop_return_context_active() -> bool { SHOP_RETURN_CONTEXT_ACTIVE.load(Ordering::Acquire) }

pub(super) fn shop_unload_active() -> bool { SHOP_UNLOAD_ACTIVE.load(Ordering::Acquire) }

pub(super) fn serve_active() -> bool { SERVE_ACTIVE.load(Ordering::Acquire) }

pub(super) fn third_video_game_menu_active() -> bool { THIRD_VIDEO_GAME_MENU_ACTIVE.load(Ordering::Acquire) }

pub(super) fn arcade_selection_active() -> bool { ARCADE_SELECTION_ACTIVE.load(Ordering::Acquire) }
pub(super) fn menu_scroll_active() -> bool { MENU_SCROLL_ACTIVE.load(Ordering::Acquire) }

pub(super) fn twin_shooter_active() -> bool { TWIN_SHOOTER_ACTIVE.load(Ordering::Acquire) }

pub(super) fn new_video_game_stick() -> (f32, f32) {
    let x = f32::from_bits(NEW_GAME_AIM_X.load(Ordering::Relaxed));
    let raw_y = f32::from_bits(NEW_GAME_AIM_Y.load(Ordering::Relaxed));
    let y = if TWIN_SHOOTER_ACTIVE.load(Ordering::Relaxed) { raw_y } else { raw_y / 0.71 };
    let length = x.hypot(y);
    if length > 0.001 { (x / length, -y / length) } else { (1.0, 0.0) }
}

pub(super) fn new_video_game_aim() -> (f32, f32) {
    (f32::from_bits(NEW_GAME_AIM_X.load(Ordering::Relaxed)), f32::from_bits(NEW_GAME_AIM_Y.load(Ordering::Relaxed)))
}

pub(super) fn new_video_game_menu_active() -> bool { NEW_VIDEO_GAME_MENU_ACTIVE.load(Ordering::Acquire) }

pub(super) fn video_game_menu_active() -> bool { VIDEO_GAME_MENU_ACTIVE.load(Ordering::Acquire) }

pub(super) fn wardrobe_active() -> bool { CURRENT_SCENE.load(Ordering::Acquire) == Scene::Wardrobe as u8 }

pub(super) fn television_active() -> bool { CURRENT_SCENE.load(Ordering::Acquire) == Scene::Television as u8 }

pub(super) fn bomb_placement_active() -> bool { CURRENT_SCENE.load(Ordering::Acquire) == Scene::BombPlacement as u8 }

pub(super) fn gym_workout_active() -> bool { CURRENT_SCENE.load(Ordering::Acquire) == Scene::GymWorkout as u8 }

pub(super) fn nightclub_active() -> bool { CURRENT_SCENE.load(Ordering::Acquire) == Scene::Nightclub as u8 }

pub(super) fn drone_active() -> bool { CURRENT_SCENE.load(Ordering::Acquire) == Scene::Drone as u8 }

pub(super) fn drone_pad(pad: &mut PadState, keys: &[KeyState]) {
    let on = |vk| -> f32 { if mouse::bound_vk_held(keys, 0, vk) { 1.0 } else { 0.0 } };
    if on(b'Q') != 0.0 { pad.buttons |= super::LEFT_SHOULDER; }
    if on(b'E') != 0.0 { pad.buttons |= RIGHT_SHOULDER; }
    pad.left_trigger = on(b'K');
    pad.right_trigger = on(b'I');
    pad.left_x = on(b'D') - on(b'A');
    pad.left_y = on(b'W') - on(b'S');
    pad.right_x = on(b'L') - on(b'J');
}

pub(super) fn mosquito_pad(pad: &mut PadState, keys: &[KeyState], now: u64) {
    let on = |vk| -> f32 { if mouse::bound_vk_held(keys, 0, vk) { 1.0 } else { 0.0 } };
    pad.left_trigger = on(0x11).max(on(0xa2)).max(on(0xa3));
    pad.right_trigger = on(0x20);
    pad.left_x = on(b'D') - on(b'A');
    pad.left_y = on(b'W') - on(b'S');
    let at = MOSQUITO_MOTION_AT.load(Ordering::Acquire);
    if at != 0 && now.saturating_sub(at - 1) <= 120_000 {
        pad.right_x = f32::from_bits(MOSQUITO_X.load(Ordering::Relaxed));
        pad.right_y = -f32::from_bits(MOSQUITO_Y.load(Ordering::Relaxed));
    } else { pad.right_x = 0.0; pad.right_y = 0.0; }
}

static SAFE_ENTRY: AtomicBool = AtomicBool::new(false);

pub(super) fn safe_entry_active() -> bool { SAFE_ENTRY.load(Ordering::Acquire) }

static FOOT_SHOP: AtomicBool = AtomicBool::new(false);
static VEHICLE_SHOP: AtomicBool = AtomicBool::new(false);
static FRONTEND_MENU_MODE: AtomicU8 = AtomicU8::new(0);
static FRONTEND_MENU_NAV: Mutex<(u64, u32)> = Mutex::new((0, 0));
static FOOT_RADIO_MENU: AtomicBool = AtomicBool::new(false);

#[cfg(test)]
#[test]
fn drone_and_mosquito_pads_keep_the_documented_fixed_key_contract() {
    let keys = |values: &[u8]| {
        values
            .iter()
            .copied()
            .map(|virtual_key| KeyState {
                virtual_key,
                ..KeyState::default()
            })
            .collect::<Vec<_>>()
    };

    let mut drone = PadState::default();
    drone_pad(&mut drone, &keys(&[b'Q', b'E', b'I', b'D', b'W', b'L']));
    assert_eq!(drone.buttons, super::LEFT_SHOULDER | RIGHT_SHOULDER);
    assert_eq!(drone.left_trigger, 0.0);
    assert_eq!(drone.right_trigger, 1.0);
    assert_eq!(drone.left_x, 1.0);
    assert_eq!(drone.left_y, 1.0);
    assert_eq!(drone.right_x, 1.0);

    let mut reverse = PadState::default();
    drone_pad(&mut reverse, &keys(&[b'K', b'A', b'S', b'J']));
    assert_eq!(reverse.buttons, 0);
    assert_eq!(reverse.left_trigger, 1.0);
    assert_eq!(reverse.right_trigger, 0.0);
    assert_eq!(reverse.left_x, -1.0);
    assert_eq!(reverse.left_y, -1.0);
    assert_eq!(reverse.right_x, -1.0);

    MOSQUITO_MOTION_AT.store(0, Ordering::Release);
    let mut mosquito = PadState::default();
    mosquito_pad(&mut mosquito, &keys(&[0x11, 0x20, b'D', b'W']), 0);
    assert_eq!(mosquito.left_trigger, 1.0);
    assert_eq!(mosquito.right_trigger, 1.0);
    assert_eq!(mosquito.left_x, 1.0);
    assert_eq!(mosquito.left_y, 1.0);
    assert_eq!(mosquito.right_x, 0.0);
    assert_eq!(mosquito.right_y, 0.0);
}

pub(super) fn vehicle_audio_active() -> bool {
    CURRENT_SCENE.load(Ordering::Acquire) == Scene::VehicleAudio as u8
}

fn scene_from_contexts(contexts: &[u32]) -> Scene {
    if contexts.contains(&name_hash("PhotoMode")) && contexts.contains(&0xd60d_9673) { Scene::PhotoDialog }
    else if contexts.contains(&name_hash("PhotoMode")) { Scene::Photo }
    else if contexts.contains(&name_hash("DocumentMenus")) { Scene::Document }
    else if contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0x2582_3d28)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::PaperInspect }
    else if contexts.contains(&0x3b23_f0a2) && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::TelevisionView }
    else if contexts.contains(&0xae76_a193) && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::Television }
    else if contexts.contains(&0x38d8_1794) && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::Alarm }
    else if contexts.contains(&0xb159_ff20) && contexts.contains(&0xf7e3_5c23) && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::Bed }
    else if contexts.iter().any(|h| [0x908c_e3b8, 0xeac5_f72d, 0x8887_6a14, 0x3086_6295, 0x7f93_b6f9].contains(h)) { Scene::Phone }
    else if contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0x0879_24b0)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::Browse }
    else if contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0xf125_2c90)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::Meditation }
    else if contexts.contains(&0x7685_ccab)
        && !(contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0xed4a_bc4c) && !contexts.contains(&name_hash("InVehicle")))
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::Wardrobe }
    else if contexts.contains(&0x8ea6_c6e8) && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::BombPlacement }
    else if contexts.contains(&0x6b05_72b8) && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::Nightclub }
    else if contexts.contains(&name_hash("MinigameFishing")) && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::Fishing }
    else if contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0x7b73_cede)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::GrappleCounter }
    else if contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0xed4a_bc4c)
        && !contexts.contains(&0xa31a_91f2) && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::OnFootShop }
    else if contexts.contains(&name_hash("InVehicle")) && contexts.contains(&0x2fa3_a5a7) { Scene::VehicleAudio }
    else if contexts.contains(&name_hash("InVehicle")) && contexts.contains(&0xb79e_b3b1)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::Drone }
    else if contexts.contains(&name_hash("InVehicle")) && contexts.contains(&0xed4a_bc4c)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::VehicleRegistration }
    else if contexts.contains(&0xa31a_91f2) && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { Scene::LadderRepair }
    else if contexts.contains(&0x3053_af51) { Scene::Radar }
    else { Scene::Normal }
}

fn gym_scene(scene: Scene, contexts: &[u32], gym: bool) -> Scene {
    if scene == Scene::Normal && gym && contexts.contains(&name_hash("OnFoot"))
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673)
    {
        if contexts.contains(&0x495b_b41a) { Scene::GymMenu } else { Scene::GymWorkout }
    } else { scene }
}

fn order_menu_scene(scene: Scene, contexts: &[u32], order: bool) -> Scene {
    if scene == Scene::Normal && (order || contexts.contains(&0xcd12_9902))
        && contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0x495b_b41a)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673)
    { Scene::OrderMenu } else { scene }
}

fn heal_prompt_context(scene: Scene, contexts: &[u32], wheel_active: bool, on_map: bool) -> bool {
    !on_map && scene == Scene::Normal && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673)
        && (wheel_active || contexts.contains(&name_hash("OnFoot")))
}

fn incoming_phone_call(scene: Scene, contexts: &[u32]) -> bool {
    scene == Scene::Phone && contexts.contains(&0x4ee8_38ec)
}

fn phone_action_suppressed(index: usize, phone: bool, incoming_call: bool, wait_release: bool) -> bool {
    (index == 56 && ((phone && !incoming_call) || wait_release))
        || (phone && (incoming_call || wait_release) && [375, 387, 397, 426].contains(&index))
}

fn phone_call_action(index: usize, answer_allowed: bool, hangup_ready: bool, answer_value: f32) -> Option<f32> {
    match index {
        56 if !answer_allowed => Some(0.0),
        839 => Some(if hangup_ready { answer_value } else { 0.0 }),
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn healing_prompt_context_excludes_menus_and_other_scenes() {
    let on_foot = [name_hash("OnFoot")];
    assert!(heal_prompt_context(Scene::Normal, &on_foot, false, false));
    assert!(heal_prompt_context(Scene::Normal, &[], true, false));
    assert!(!heal_prompt_context(Scene::Normal, &on_foot, false, true));
    assert!(!heal_prompt_context(Scene::Normal, &[on_foot[0], 0x4418_df2d], true, false));
    assert!(!heal_prompt_context(Scene::Normal, &[on_foot[0], 0xd60d_9673], true, false));
    assert!(!heal_prompt_context(Scene::Phone, &on_foot, true, false));
    assert!(!heal_prompt_context(Scene::Normal, &[], false, false));
}

fn scene_bindings(scene: Scene, base: &[Binding], hashes: &[u32], custom: &HashMap<String, String>) -> Vec<Binding> {
    let overrides: &[(usize, &str)] = match scene {
        Scene::Normal => &[],
        Scene::Wardrobe => &[(425, "F"), (426, "R"), (433, "Q"), (434, "E")],
        Scene::TelevisionView => &[(61, "R"), (429, "WheelUp"), (430, "WheelDown"), (431, "Q"), (432, "E")],
        Scene::Television => &[(61, "F"), (427, "R"), (429, "WheelUp"), (430, "WheelDown"), (431, "Q"), (432, "E")],
        Scene::Bed => &[(429, "T"), (427, "F"), (425, "E"), (426, "R")],
        Scene::Alarm => &[(429, "WheelUp"), (430, "WheelDown"), (425, "F"), (426, "R")],
        Scene::SelectionMenu => &[(396, "Space"), (397, "R"), (425, "Space"), (426, "R")],
        Scene::BombPlacement => &[(64, "R"), (460, "R"), (650, "R")],
        Scene::Nightclub => &[(426, "Backspace"), (449, "1, -2"), (450, "3, -4"), (803, "Q"), (804, "E")],
        Scene::Drone => &[(6, "L, -J"), (178, "I"), (179, "K"), (218, "D, -A"), (224, "S, -W"), (235, "Q"), (236, "E")],
        // The mouse turns the paper as it does without a scene (the base `MouseX`/`MouseY`), with I/J/K/L beside it.
        Scene::PaperInspect => &[(116, "MouseX, L, -J"), (117, "MouseY, K, -I"), (426, "R")],
        Scene::Browse => &[(6, "L, -J"), (7, "K, -I"), (426, "Backspace"), (699, "L, -J"), (700, "K, -I")],
        Scene::GrappleCounter => &[(321, "Mouse1"), (322, "Mouse1")],
        Scene::Meditation => &[(650, "Backspace"), (697, "D, -A"), (698, "S, -W"), (699, "L, -J"), (700, "K, -I"), (707, "Mouse1"), (708, "Mouse2")],
        Scene::Fishing => &[],
        Scene::OrderMenu => &[(396, "Space"), (397, "Backspace"), (425, "Space"), (426, "Backspace")],
        Scene::GymMenu => &[(426, "Backspace"), (460, "Backspace"), (650, "Backspace")],
        Scene::GymWorkout => &[(64, "R"), (460, "R"), (650, "R")],
        Scene::LadderRepair => &[(396, "Space"), (425, "Space")],
        Scene::OnFootShop => &[(426, "Backspace")],
        Scene::VehicleRegistration => &[(426, "Backspace"), (433, "Q"), (434, "E")],
        Scene::Radar => &[(1, "C"), (64, "R"), (362, "M"), (524, "Mouse1"), (854, "Q"), (855, "none")],
        Scene::Photo => &[(6, "L, -J"), (7, "K, -I"), (65, "D, -A"), (66, "S, -W"), (423, "S, -W"), (424, "D, -A"),
            (433, "PageUp"), (434, "PageDown"), (435, "Q"), (436, "E"),
            (517, "Space"), (518, "Esc"), (519, "R"), (524, "R")],
        Scene::Document => &[(426, "Tab")],
        Scene::PhotoDialog => &[(671, "Esc")],
        Scene::FrontendDialog => &[(670, "Space"), (671, "Esc")],
        Scene::Phone => &[(396, "Space"), (425, "Space"), (375, "T"), (380, "Down, WheelDown"), (381, "Up, WheelUp"), (387, "T"), (389, "Down, S, WheelDown, -Up, -W, -WheelUp"), (393, "-Up, Down"), (397, "T"), (400, "WheelUp"), (401, "WheelDown"), (414, "Up, W, WheelUp"), (415, "Down, S, WheelDown"), (426, "T"), (427, "Tab"), (429, "Up, WheelUp"), (430, "Down, WheelDown"), (433, "WheelUp"), (434, "WheelDown"), (443, "Up"), (444, "Down"), (450, "-Up, Down")],
        Scene::VehicleAudio => &[(393, "WheelDown, -WheelUp"), (443, "WheelUp"), (444, "WheelDown"), (450, "WheelDown, -WheelUp"), (778, "F"), (781, "R"),
            (824, "Tab"), (825, "Mouse1"), (826, "Mouse2"), (828, "Mouse1"), (829, "Mouse2")],
    };
    let mut result = base.to_vec();
    for &(index, value) in overrides {
        let Some(target) = hashes.get(index) else { continue };
        if let Some(binding) = result.iter_mut().find(|binding| resolved_hash(&binding.name, hashes) == Some(*target)) {
            let Some(prefix) = scene_prefix(scene) else { break };
            let named = format!("{prefix}_{}", CATALOG[index].0);
            let numeric = format!("{prefix}_action_{index}");
            let value = custom.get(&named).or_else(|| custom.get(&numeric)).map_or(value, String::as_str);
            binding.sources = parse_sources(value).expect("validated scene binding");
        }
    }
    if scene == Scene::GrappleCounter {
        let counter = target_binding(&result, hashes, 322).map(|binding| binding.sources.clone());
        if let Some(sources) = counter && let Some(binding) = result.iter_mut().find(|binding| resolved_hash(&binding.name, hashes) == hashes.get(321).copied()) {
            binding.sources = sources;
        }
    }
    if scene == Scene::Radar && target_binding(&result, hashes, 1).is_some_and(|binding| {
        binding.sources.iter().any(|&(sign, source)| sign > 0.0 && source == Source::Key(b'C'))
    }) {
        for index in [55, 61, 62, 63, 113, 134] {
            let Some(target) = hashes.get(index) else { continue };
            if let Some(binding) = result.iter_mut().find(|binding| resolved_hash(&binding.name, hashes) == Some(*target)) {
                binding.sources.retain(|&(_, source)| source != Source::Key(b'C'));
            }
        }
    }
    result
}

fn effective_bindings(scene: Scene, base: Arc<Vec<Binding>>, hashes: &[u32]) -> (Arc<Vec<Binding>>, bool) {
    thread_local! {
        static CACHE: std::cell::RefCell<Option<(Scene, Arc<Vec<Binding>>, Arc<Vec<Binding>>)>> = const { std::cell::RefCell::new(None) };
    }
    CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();
        if let Some((previous_scene, previous_base, effective)) = &*cache
            && *previous_scene == scene && Arc::ptr_eq(previous_base, &base) { return (Arc::clone(effective), false); }
        let effective = Arc::new(scene_bindings(scene, &base, hashes, &mouse::scene_config()));
        *cache = Some((scene, base, Arc::clone(&effective)));
        (effective, true)
    })
}

#[derive(Default)]
struct PromptPublication(Option<(Scene, Arc<Vec<Binding>>)>);

impl PromptPublication {
    fn update(&mut self, scene: Scene, base: Arc<Vec<Binding>>, publish: impl FnOnce() -> bool) {
        if self.0.as_ref().is_some_and(|(previous, bindings)| *previous == scene && Arc::ptr_eq(bindings, &base)) { return; }
        if publish() { self.0 = Some((scene, base)); }
    }
}

static PROMPT_PUBLICATION: Mutex<PromptPublication> = Mutex::new(PromptPublication(None));

#[derive(Default)]
struct PhotoDialogOrigin { requested: Option<Instant>, active: bool }

impl PhotoDialogOrigin {
    fn classify(&mut self, contexts: &[u32], escape_held: bool, escape_pressed: bool, now: Instant) -> Scene {
        let scene = scene_from_contexts(contexts);
        if scene == Scene::Photo && (escape_held || escape_pressed) {
            self.requested = Some(now);
        }
        let modal = contexts.contains(&0xd60d_9673);
        if modal && (scene == Scene::PhotoDialog || self.active || self.requested.is_some_and(|at| now.saturating_duration_since(at) <= Duration::from_secs(2))) {
            self.active = true;
            return Scene::PhotoDialog;
        }
        if !modal { self.active = false; }
        if self.requested.is_some_and(|at| now.saturating_duration_since(at) > Duration::from_secs(2)) { self.requested = None; }
        scene
    }
}

#[derive(Default)]
struct FrontendDialogOrigin { last_menu: Option<Instant>, active: bool }

impl FrontendDialogOrigin {
    fn classify(&mut self, contexts: &[u32], scene: Scene, now: Instant) -> Scene {
        let menu = contexts.contains(&0x4418_df2d);
        let modal = contexts.contains(&0xd60d_9673);
        if menu && !modal { self.last_menu = Some(now); }
        if scene == Scene::Normal && modal && (self.active || menu || self.last_menu.is_some_and(|at| now.saturating_duration_since(at) <= Duration::from_secs(2))) {
            self.active = true;
            return Scene::FrontendDialog;
        }
        if !modal || scene != Scene::Normal { self.active = false; }
        if self.last_menu.is_some_and(|at| now.saturating_duration_since(at) > Duration::from_secs(2)) { self.last_menu = None; }
        scene
    }
}

fn contexts_at_input_tick(base: usize) -> ([u32; 0x100], usize) {
    // SAFETY: installation verified the title hash; the mapper lock is held by the title.
    unsafe {
        let slots = ((base + CONTEXT_SLOTS) as *const u32).read_unaligned().min(0x100);
        let user = u32::from(((base + CONTEXT_USER) as *const u8).read());
        let top: unsafe extern "C" fn(*mut u32, u32, u32) = std::mem::transmute(base + CONTEXT_TOP);
        let mut contexts = [0; 0x100];
        let mut count = 0;
        for slot in 0..slots {
            let mut hash = 0;
            top(&mut hash, user, slot);
            if hash != 0 { contexts[count] = hash; count += 1; }
        }
        (contexts, count)
    }
}

fn scene_at_input_tick(contexts: &[u32], escape_held: bool, escape_pressed: bool) -> Scene {
    thread_local! {
        static PHOTO_ORIGIN: std::cell::RefCell<PhotoDialogOrigin> = std::cell::RefCell::new(PhotoDialogOrigin::default());
        static FRONTEND_ORIGIN: std::cell::RefCell<FrontendDialogOrigin> = std::cell::RefCell::new(FrontendDialogOrigin::default());
    }
    let now = Instant::now();
    let scene = PHOTO_ORIGIN.with(|origin| origin.borrow_mut().classify(contexts, escape_held, escape_pressed, now));
    let scene = FRONTEND_ORIGIN.with(|origin| origin.borrow_mut().classify(contexts, scene, now));
    let now = super::now();
    if contexts.contains(&0xb79e_b3b1) { DRONE_CONTEXT_AT.store(now.saturating_add(1), Ordering::Release); }
    if contexts.contains(&0x4418_df2d) || contexts.contains(&0xd60d_9673) { DRONE_CONTEXT_AT.store(0, Ordering::Release); }
    let drone_at = DRONE_CONTEXT_AT.load(Ordering::Acquire);
    if matches!(scene, Scene::Normal | Scene::Drone) && contexts.contains(&name_hash("InVehicle"))
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673)
        && drone_at != 0 && now.saturating_sub(drone_at - 1) <= 300_000 { return Scene::Drone; }
    let scene = gym_scene(scene, contexts, gym_active(now));
    let scene = order_menu_scene(scene, contexts, order_active(now));
    if scene == Scene::Normal && contexts.contains(&0x495b_b41a)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) { return Scene::SelectionMenu; }
    if scene == Scene::Normal && browse_active(now) && contexts.contains(&name_hash("OnFoot"))
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673)
    { Scene::Browse } else { scene }
}

#[derive(Default)]
struct PhotoDialogGate { active: bool, wait_release: bool }

impl PhotoDialogGate {
    fn allow_cancel(&mut self, dialog: bool, escape_held: bool) -> bool {
        if !dialog { *self = Self::default(); return true; }
        if !self.active { self.active = true; self.wait_release = escape_held; }
        if self.wait_release {
            if !escape_held { self.wait_release = false; }
            false
        } else { true }
    }
}

#[derive(Default)]
struct PhoneToggleGate { was_phone: bool, wait_release: bool }

impl PhoneToggleGate {
    fn update(&mut self, phone: bool, key_held: bool) -> bool {
        if phone != self.was_phone {
            self.was_phone = phone;
            self.wait_release = key_held;
        }
        if !key_held { self.wait_release = false; }
        self.wait_release
    }
}

#[derive(Default)]
struct PhoneQuickAppGate {
    down_at: u64,
    hold_fired: bool,
    hold_until: u64,
    tap_until: u64,
}

impl PhoneQuickAppGate {
    /// Returns `(suppress_phone, pulse_phone, fire_quick_app)`.
    fn update(&mut self, available: bool, key_held: bool, now: u64) -> (bool, bool, bool) {
        if !available {
            self.hold_until = 0;
            if !key_held {
                self.down_at = 0;
                self.hold_fired = false;
                self.tap_until = 0;
            }
            return (false, false, false);
        }
        if key_held {
            if self.down_at == 0 {
                self.down_at = now.max(1);
                self.hold_fired = false;
            } else if !self.hold_fired && now.saturating_sub(self.down_at) >= 280_000 {
                self.hold_fired = true;
                self.hold_until = now.saturating_add(120_000);
            }
            return (true, false, self.hold_until != 0 && now < self.hold_until);
        }
        self.hold_until = 0;
        let down_at = std::mem::take(&mut self.down_at);
        let hold_fired = std::mem::take(&mut self.hold_fired);
        if down_at != 0 && !hold_fired {
            self.tap_until = now.saturating_add(60_000);
            return (false, true, false);
        }
        if self.tap_until != 0 {
            if now < self.tap_until { return (false, true, false); }
            self.tap_until = 0;
        }
        (false, false, false)
    }
}

/// The actions that accelerate a vehicle, and a car of its own.
#[cfg(windows)]
const ACCELERATE: [usize; 2] = [165, 293];

static BASE: AtomicUsize = AtomicUsize::new(0);
static HASHES: OnceLock<Vec<u32>> = OnceLock::new();

fn resolve(name: &str, hashes: &[u32]) -> Result<u32, String> {
    if EXTRA_CATALOG.iter().any(|(key, _)| *key == name) {
        return resolved_hash(name, hashes).ok_or_else(|| format!("invalid action: {name}"));
    }
    if let Some(index) = name.strip_prefix("action_") {
        return index.parse::<usize>().ok().and_then(|i| hashes.get(i).copied())
            .ok_or_else(|| format!("invalid action index: {name}"));
    }
    let hash = name_hash(name);
    if hashes.contains(&hash) { Ok(hash) } else { Err(format!("action not present in this game build: {name}")) }
}

fn resolved_hash(name: &str, hashes: &[u32]) -> Option<u32> {
    if let Some(hex) = name.strip_prefix("action_hash_") { return u32::from_str_radix(hex, 16).ok(); }
    if let Some(index) = name.strip_prefix("action_") {
        return index.parse::<usize>().ok().and_then(|i| hashes.get(i).copied());
    }
    Some(name_hash(name))
}

fn target_binding<'a>(bindings: &'a [Binding], hashes: &[u32], index: usize) -> Option<&'a Binding> {
    let target = *hashes.get(index)?;
    bindings.iter().find(|binding| !binding.sources.is_empty() && resolved_hash(&binding.name, hashes) == Some(target))
}

pub(super) fn camera_motion(dx: f32, dy: f32) -> [f32; 2] {
    let Some(hashes) = HASHES.get() else { return [0.0; 2] };
    let bindings = mouse::action_bindings();
    let axis = |index| {
        target_binding(&bindings, hashes, index).map_or(0.0, |binding| {
            let mut positive = 0.0f32;
            let mut negative = 0.0f32;
            for &(sign, source) in &binding.sources {
                let value = match source { Source::MouseX => dx, Source::MouseY => dy, _ => 0.0 } * sign;
                positive = positive.max(value);
                negative = negative.min(value);
            }
            positive + negative
        })
    };
    [axis(6), axis(7)]
}

fn map_source_value(binding: Option<&Binding>, vk: Option<u8>, wheel: i32) -> f32 {
    let Some(binding) = binding else { return 0.0 };
    let mut positive = 0.0f32;
    let mut negative = 0.0f32;
    for &(sign, source) in &binding.sources {
        let value = match source {
            Source::Key(key) if Some(key) == vk => 120.0,
            Source::WheelUp => wheel.max(0) as f32,
            Source::WheelDown => -(wheel.min(0) as f32),
            _ => 0.0,
        } * sign;
        positive = positive.max(value);
        negative = negative.min(value);
    }
    positive + negative
}

pub(super) fn map_mouse_input(vk: Option<u8>, wheel: i32, norm: [f32; 2]) {
    let Some(hashes) = HASHES.get() else { return };
    let bindings = mouse::action_bindings();
    for (index, operation) in [(517, crate::mapmouse::Operation::Waypoint), (519, crate::mapmouse::Operation::Marker)] {
        if map_source_value(target_binding(&bindings, hashes, index), vk, wheel) > 0.0 {
            crate::mapmouse::queue_operation(operation, Some(norm));
        }
    }
    let zoom_out = map_source_value(target_binding(&bindings, hashes, 435), vk, wheel);
    let zoom_in = map_source_value(target_binding(&bindings, hashes, 436), vk, wheel);
    crate::mapmouse::queue_wheel((zoom_in - zoom_out).round() as i32);
}


/// The one key bound to action `index` in direction `positive`, or `None` where it has
/// none or more than one (or, `whole`, any source in the other direction).
fn single_key(bindings: &[Binding], hashes: &[u32], index: usize, positive: bool, whole: bool) -> Option<u32> {
    let sources = &target_binding(bindings, hashes, index)?.sources;
    if whole && sources.iter().any(|&(sign, _)| (sign > 0.0) != positive) {
        return None;
    }
    let mut matching = sources.iter().filter(|&&(sign, _)| (sign > 0.0) == positive);
    let &(_, source) = matching.next()?;
    matching.next().is_none().then(|| source.prompt_parameter())
}

/// The nightclub's remappable keys in the scene's effective bindings
/// ([`larp_game::prompts::NightclubKeys`]).
fn nightclub_keys(bindings: &[Binding], hashes: &[u32]) -> larp_game::prompts::NightclubKeys {
    let key = |index, positive, whole| single_key(bindings, hashes, index, positive, whole);
    larp_game::prompts::NightclubKeys {
        cancel: key(426, true, true),
        look: [key(449, true, false), key(449, false, false), key(450, true, false), key(450, false, false)],
        pair: [key(803, true, true), key(804, true, true)],
    }
}

fn binding_prompts(bindings: &[Binding], hashes: &[u32]) -> Vec<(u32, Vec<u32>)> {
    let mut prompts: BTreeMap<_, _> = hashes.iter().map(|&hash| (hash, Vec::new())).collect();
    for binding in bindings {
        if binding.sources.is_empty() { continue; }
        if let Ok(hash) = resolve(&binding.name, hashes) {
            let mut parameters = Vec::new();
            for &(_, source) in &binding.sources {
                let parameter = source.prompt_parameter();
                if !parameters.contains(&parameter) { parameters.push(parameter); }
            }
            prompts.insert(hash, parameters);
        }
    }
    prompts.into_iter().collect()
}

pub(super) fn prompt_bindings() -> Vec<(u32, Vec<u32>)> {
    HASHES.get().map_or_else(Vec::new, |hashes| binding_prompts(&mouse::action_bindings(), hashes))
}


pub(crate) fn validate(bindings: &[Binding]) -> Result<(), String> {
    let Some(hashes) = HASHES.get() else { return Ok(()) };
    let mut assigned = std::collections::BTreeSet::new();
    for binding in bindings {
        let resolved = resolve(&binding.name, hashes)?;
        if !binding.sources.is_empty() && !assigned.insert(resolved) {
            return Err(format!("action configured twice through a name and a numeric index: {}", binding.name));
        }
    }
    Ok(())
}

pub(super) fn fire(keys: &[KeyState], buttons: u32, enabled: bool) -> bool {
    if !enabled { return false; }
    let Some(hashes) = HASHES.get() else { return false };
    let base = mouse::action_bindings();
    let buttons = if CURRENT_SCENE.load(Ordering::Acquire) == Scene::GrappleCounter as u8 {
        let bindings = effective_bindings(Scene::GrappleCounter, Arc::clone(&base), hashes).0;
        if target_binding(&bindings, hashes, 322).is_some_and(|binding| binding.sources.contains(&(1.0, Source::Key(1)))) { buttons & !mouse::MB_LEFT } else { buttons }
    } else { buttons };
    fire_binding(&base, hashes, keys, buttons)
}

fn fire_binding(bindings: &[Binding], hashes: &[u32], keys: &[KeyState], buttons: u32) -> bool {
    target_binding(bindings, hashes, 51)
        .is_some_and(|binding| evaluate(binding, keys, buttons, 0.0, 0.0, 0) > 0.0)
}

fn minigame_mouse_trigger(bindings: &[Binding], hashes: &[u32], puzzle: mouse::PuzzleMode) -> bool {
    puzzle != mouse::PuzzleMode::None && target_binding(bindings, hashes, 51)
        .is_some_and(|binding| binding.sources.iter().any(|&(sign, source)| sign > 0.0 && source == Source::Key(1)))
}

#[cfg(test)]
#[test]
fn minigame_mouse_prompt_follows_the_actual_trigger_binding() {
    let hashes: Vec<_> = (0..ACTION_COUNT as u32).collect();
    let binding = |sources| vec![Binding { name: "action_51".to_owned(), sources: parse_sources(sources).unwrap() }];
    assert!(minigame_mouse_trigger(&binding("Mouse1"), &hashes, mouse::PuzzleMode::Left));
    assert!(minigame_mouse_trigger(&binding("Z, Mouse1"), &hashes, mouse::PuzzleMode::Both));
    assert!(!minigame_mouse_trigger(&binding("Z"), &hashes, mouse::PuzzleMode::Left));
    assert!(!minigame_mouse_trigger(&binding("-Mouse1"), &hashes, mouse::PuzzleMode::Left));
    assert!(!minigame_mouse_trigger(&binding("Mouse1"), &hashes, mouse::PuzzleMode::None));
}

fn binding_value(bindings: &[Binding], hashes: &[u32], index: usize, keys: &[KeyState], buttons: u32) -> f32 {
    target_binding(bindings, hashes, index).map_or(0.0, |binding| evaluate(binding, keys, buttons, 0.0, 0.0, 0))
}

fn named_value(bindings: &[Binding], name: &str, keys: &[KeyState], buttons: u32) -> f32 {
    bindings.iter().find(|binding| binding.name == name)
        .map_or(0.0, |binding| evaluate(binding, keys, buttons, 0.0, 0.0, 0))
}

fn flight_pad(bindings: &[Binding], hashes: &[u32], keys: &[KeyState], buttons: u32) -> PadState {
    let value = |index| binding_value(bindings, hashes, index, keys, buttons);
    let mut pad = PadState {
        right_trigger: value(178).clamp(0.0, 1.0),
        left_trigger: value(179).clamp(0.0, 1.0),
        left_x: (value(218) + value(220) - value(219)).clamp(-1.0, 1.0),
        left_y: -(value(224) + value(225) - value(226)).clamp(-1.0, 1.0),
        ..PadState::default()
    };
    if value(182) > 0.0 { pad.buttons |= X; }
    if value(183) > 0.0 { pad.buttons |= B; }
    if value(230) > 0.0 { pad.buttons |= RIGHT_SHOULDER; }
    pad
}

const FLIGHT_NATIVE_ACTIONS: &[usize] = &[178, 179, 182, 183, 218, 219, 220, 221, 222, 223, 224, 225, 226, 227, 228, 229, 230];

fn flight_action_uses_pad(seat: crate::vehicle::Seat, hash: u32, hashes: &[u32]) -> bool {
    seat == crate::vehicle::Seat::AircraftPilot
        && FLIGHT_NATIVE_ACTIONS.iter().any(|&index| Some(hash) == hashes.get(index).copied())
}

fn native_wheel(bindings: &[Binding], hashes: &[u32], keys: &[KeyState], buttons: u32) -> bool {
    // Quick Equip Item (560) remains a separate tap action; it must not open the wheel.
    binding_value(bindings, hashes, 74, keys, buttons) > 0.0
        || named_value(bindings, "action_hash_c294bf44", keys, buttons) > 0.0
}

fn native_pad_action(hash: u32, hashes: &[u32]) -> bool {
    [25, 74].into_iter().any(|index| Some(hash) == hashes.get(index).copied())
}

/// Whether the title gets the action through the pad's buttons and not under its own hash.
fn action_is_handled_natively(binding: &Binding, hash: u32, hashes: &[u32]) -> bool {
    binding.name == "action_hash_c294bf44" || native_pad_action(hash, hashes)
}

/// Return the physical virtual keys represented by a logical modifier binding.
fn physical_key_variants(vk: u8) -> ([u8; 2], usize) {
    match vk {
        0x10 => ([0xA0, 0xA1], 2), // VK_SHIFT -> left/right Shift
        0x11 => ([0xA2, 0xA3], 2), // VK_CONTROL -> left/right Control
        0x12 => ([0xA4, 0xA5], 2), // VK_MENU -> left/right Alt
        _ => ([vk, 0], 1),
    }
}

fn wheel_consumes_physical_key(
    physical_vk: u8,
    wheel_action: Option<&Binding>,
    wheel_alias: Option<&Binding>,
    wheel_keys: &[KeyState],
    wheel_buttons: u32,
) -> bool {
    if !mouse::bound_vk_held(wheel_keys, wheel_buttons, physical_vk) {
        return false;
    }

    [wheel_action, wheel_alias].into_iter().flatten().any(|binding| {
        binding.sources.iter().any(|&(sign, source)| {
            sign > 0.0
                && matches!(source, Source::Key(wheel_vk) if {
                    let (variants, count) = physical_key_variants(wheel_vk);
                    variants[..count].contains(&physical_vk)
                })
        })
    })
}

/// Evaluate Quick Equip while the native wheel is open, removing only the physical
/// key/button contributions that are actively bound to the wheel. Non-key sources
/// and an unconsumed side of a generic modifier remain available to the title.
fn evaluate_quick_equip_while_wheel_open(
    binding: &Binding,
    bindings: &[Binding],
    hashes: &[u32],
    action_keys: &[KeyState],
    action_buttons: u32,
    dx: f32,
    dy: f32,
    wheel: i32,
    wheel_keys: &[KeyState],
    wheel_buttons: u32,
) -> f32 {
    let wheel_action = target_binding(bindings, hashes, 74)
        .filter(|binding| evaluate(binding, wheel_keys, wheel_buttons, 0.0, 0.0, 0) > 0.0);
    let wheel_alias = bindings.iter()
        .find(|binding| binding.name == "action_hash_c294bf44")
        .filter(|binding| evaluate(binding, wheel_keys, wheel_buttons, 0.0, 0.0, 0) > 0.0);
    let mut positive = 0.0f32;
    let mut negative = 0.0f32;

    for &(sign, source) in &binding.sources {
        let evaluated_source = match source {
            Source::Key(vk) => {
                let (variants, count) = physical_key_variants(vk);
                if variants[..count].iter().any(|&physical_vk| {
                    mouse::bound_vk_held(action_keys, action_buttons, physical_vk)
                        && !wheel_consumes_physical_key(
                            physical_vk,
                            wheel_action,
                            wheel_alias,
                            wheel_keys,
                            wheel_buttons,
                        )
                }) {
                    1.0
                } else {
                    0.0
                }
            }
            _ => source_value(source, action_keys, action_buttons, dx, dy, wheel),
        };
        let value = evaluated_source * sign;
        positive = positive.max(value);
        negative = negative.min(value);
    }

    (positive + negative).clamp(-1.0, 1.0)
}

pub(super) fn wheel_opening(keys: &[KeyState], buttons: u32, enabled: bool) -> bool {
    enabled && mouse::mouse_captured() && HASHES.get().is_some_and(|hashes| native_wheel(&mouse::action_bindings(), hashes, keys, buttons))
}

fn wheel_pad(bindings: &[Binding], hashes: &[u32], keys: &[KeyState], buttons: u32, dx: f32, dy: f32, scroll: i32) -> PadState {
    let value = |index| target_binding(bindings, hashes, index)
        .map_or(0.0, |binding| evaluate(binding, keys, buttons, dx, -dy, scroll));
    let mut pad = PadState {
        right_x: value(14), right_y: -value(13),
        // Slot navigation's mouse-wheel alternates (17, 18) cycle slots with the triggers;
        // its key actions (15, 16) do not, so the category keys no longer cycle slots.
        left_trigger: value(18).clamp(0.0, 1.0),
        right_trigger: value(17).clamp(0.0, 1.0),
        ..PadState::default()
    };
    if value(24) > 0.0 || value(25) > 0.0 { pad.buttons |= RIGHT_SHOULDER; }
    if value(19) > 0.0 { pad.buttons |= Y; }
    if value(20) > 0.0 { pad.buttons |= A; }
    if value(21) > 0.0 { pad.buttons |= X; }
    if value(22) > 0.0 { pad.buttons |= B; }
    pad
}

fn vehicle_audio_pad(bindings: &[Binding], hashes: &[u32], keys: &[KeyState], buttons: u32, wheel: i32) -> PadState {
    let value = |index| target_binding(bindings, hashes, index).map_or(0.0, |binding| evaluate(binding, keys, buttons, 0.0, 0.0, wheel));
    let mut pad = PadState {
        right_y: (value(443) - value(444) - value(450)).clamp(-1.0, 1.0),
        ..PadState::default()
    };
    if value(825) > 0.0 || value(828) > 0.0 { pad.buttons |= super::LEFT_SHOULDER; }
    if value(826) > 0.0 || value(829) > 0.0 { pad.buttons |= RIGHT_SHOULDER; }
    pad
}

pub(super) fn direct_pad(keys: &[KeyState], buttons: u32, seat: crate::vehicle::Seat, enabled: bool, wheel_active: bool, motion: (f32, f32, i32)) -> PadState {
    if !enabled { return PadState::default(); }
    let Some(hashes) = HASHES.get() else { return PadState::default() };
    let menu_mode = FRONTEND_MENU_MODE.load(Ordering::Acquire);
    if matches!(menu_mode, 1 | 3) {
        let now = super::now();
        let scroll = *FRONTEND_MENU_NAV.lock().unwrap_or_else(|e| e.into_inner());
        let mut pad = PadState::default();
        if mouse::bound_vk_held(keys, buttons, 0x20) { pad.buttons |= A; }
        if mouse::bound_vk_held(keys, buttons, b'R') { pad.buttons |= X; }
        for (key, button) in [(b'W', super::UP), (b'S', super::DOWN), (b'A', super::LEFT), (b'D', super::RIGHT)] {
            if mouse::bound_vk_held(keys, buttons, key) { pad.buttons |= button; }
        }
        if now < scroll.0 { pad.buttons |= scroll.1; }
        return pad;
    }
    if VEHICLE_SHOP.load(Ordering::Acquire) {
        let scroll = *FRONTEND_MENU_NAV.lock().unwrap_or_else(|e| e.into_inner());
        let mut pad = PadState::default();
        if !FOOT_SHOP.load(Ordering::Acquire) {
        if super::now() < scroll.0 { pad.buttons |= scroll.1; }
        for (key, button) in [(b'W', super::UP), (b'S', super::DOWN)] {
            if mouse::bound_vk_held(keys, buttons, key) { pad.buttons |= button; }
        }
        }
        for (key, button) in [(0x20, A), (b'R', B), (b'A', super::LEFT), (b'D', super::RIGHT)] {
            if mouse::bound_vk_held(keys, buttons, key) { pad.buttons |= button; }
        }
        return pad;
    }
    if FOOT_RADIO_MENU.load(Ordering::Acquire) && seat == crate::vehicle::Seat::None {
        let mut pad = PadState::default();
        if buttons & mouse::MB_LEFT != 0 { pad.buttons |= super::LEFT_SHOULDER; }
        if buttons & mouse::MB_RIGHT != 0 { pad.buttons |= RIGHT_SHOULDER; }
        return pad;
    }
    let audio = vehicle_audio_active();
    let radar = radar_active() && mouse::mouse_captured();
    let base = mouse::action_bindings();
    let counter = CURRENT_SCENE.load(Ordering::Acquire) == Scene::GrappleCounter as u8;
    let bindings = if audio { effective_bindings(Scene::VehicleAudio, base, hashes).0 }
        else if counter { effective_bindings(Scene::GrappleCounter, base, hashes).0 } else { base };
    let mut pad = if audio {
        static TAB_SCROLL: Mutex<(u64, i32)> = Mutex::new((0, 0));
        let now = super::now();
        let mut scroll = TAB_SCROLL.lock().unwrap_or_else(|e| e.into_inner());
        if motion.2 != 0 { *scroll = (now + 65_000, motion.2.signum()); }
        let wheel = if now < scroll.0 { scroll.1 } else { 0 };
        drop(scroll);
        vehicle_audio_pad(&bindings, hashes, keys, buttons, wheel)
    } else if seat == crate::vehicle::Seat::AircraftPilot && !wheel_active {
        flight_pad(&bindings, hashes, keys, buttons)
    } else { PadState::default() };
    if counter && mouse::mouse_captured() && binding_value(&bindings, hashes, 322, keys, buttons) > 0.0 { pad.buttons |= X; }
    let now = super::now();
    let gym = gym_values(&bindings, hashes, keys, buttons, gym_active(now) && mouse::mouse_captured() && !audio && !wheel_active, now);
    pad.left_trigger = pad.left_trigger.max(gym[0]);
    pad.right_trigger = pad.right_trigger.max(gym[1]);
    if radar {
        pad.right_x = motion.0;
        pad.right_y = motion.1;
        if mouse::bound_vk_held(keys, buttons, b'M') { pad.buttons |= super::VIEW; }
        if mouse::bound_vk_held(keys, buttons, 0x01) { pad.buttons |= super::RIGHT_STICK; }
    }
    if seat != crate::vehicle::Seat::None && named_value(&bindings, "input_veh_open_vehicle_menu", keys, buttons) > 0.0 {
        pad.buttons |= super::LEFT;
    }
    if !audio && mouse::mouse_captured() && native_wheel(&bindings, hashes, keys, buttons) { pad.buttons |= super::LEFT_SHOULDER; }
    if !audio && mouse::mouse_captured() && binding_value(&bindings, hashes, 25, keys, buttons) > 0.0 { pad.buttons |= RIGHT_SHOULDER; }
    if !audio && wheel_active {
        let wheel = wheel_pad(&bindings, hashes, keys, buttons, motion.0, motion.1, motion.2);
        pad.buttons |= wheel.buttons;
        pad.left_trigger = pad.left_trigger.max(wheel.left_trigger);
        pad.right_trigger = pad.right_trigger.max(wheel.right_trigger);
        pad.right_x = wheel.right_x;
        pad.right_y = wheel.right_y;
    }
    pad
}

pub(crate) unsafe fn install(hash: &str, base: usize) -> Result<(), String> {
    let mode = mouse::controls_mode();
    if mode != mouse::ControlsMode::Direct { return Ok(()); }
    if hash != "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93" {
        return Err("direct action bindings are unsupported for this game build".into());
    }
    mouse::validate_actions()?;
    // SAFETY: the original title hash identifies the read-only action table.
    let hashes = unsafe { std::slice::from_raw_parts((base + ACTION_HASHES) as *const u32, ACTION_COUNT) }.to_vec();
    let _ = HASHES.set(hashes);
    validate(&mouse::action_bindings())?;
    // SAFETY: the helper checks the original call target before patching it.
    unsafe { larp_loader::callhook::redirect_call(base + UPDATE_CALL, base + UPDATE_TARGET, frame).map_err(|e| e.to_string())?; }
    // SAFETY: the verified title build and call target identify this context activation site.
    unsafe { larp_loader::callhook::redirect_call(base + 0x019c_fab2, base + 0x041c_a020, scene_context).map_err(|e| e.to_string())?; }
    BASE.store(base, Ordering::Release);
    #[cfg(windows)]
    if let Some(hashes) = HASHES.get() {
        larp_game::prompts::vehicle_rev_observer(vehicle_ring::frame, vehicle_ring::active, ACCELERATE.map(|index| hashes[index]));
    }
    Ok(())
}

unsafe extern "C" fn frame(_: *mut larp_loader::callhook::Regs) {
    if std::panic::catch_unwind(update).is_err() {
        tracing::error!("direct action input callback panicked");
        std::process::abort();
    }
}

#[derive(Default)]
struct ActionValues(Vec<(u32, f32)>);

impl ActionValues {
    fn insert(&mut self, hash: u32, value: f32) {
        match self.0.binary_search_by_key(&hash, |&(key, _)| key) {
            Ok(index) => self.0[index].1 = value,
            Err(index) => self.0.insert(index, (hash, value)),
        }
    }

    fn get(&self, hash: &u32) -> Option<&f32> {
        self.0.binary_search_by_key(hash, |&(key, _)| key).ok().map(|index| &self.0[index].1)
    }

    /// Leaves the action to the title: a controller's button for it counts, which a written 0 would cover.
    fn remove(&mut self, hash: u32) {
        if let Ok(index) = self.0.binary_search_by_key(&hash, |&(key, _)| key) { self.0.remove(index); }
    }

    /// A further key of the action, beside the configured ones.
    fn also(&mut self, hash: u32, held: bool) {
        if held { self.insert(hash, 1.0); }
    }

    /// A key in place of the configured ones, which mean something else here.
    fn only(&mut self, hash: u32, held: bool) {
        if held { self.insert(hash, 1.0); } else { self.remove(hash); }
    }
}

struct FrameScratch {
    keys: Vec<KeyState>,
    presses: Vec<(KeyState, Instant)>,
    filtered: Vec<KeyState>,
    pool_filtered: Vec<KeyState>,
    counter_filtered: Vec<KeyState>,
    current: ActionValues,
    previous: ActionValues,
    writes: Vec<(u32, f32)>,
    controls: controls::Controls,
}

impl Default for FrameScratch {
    fn default() -> Self {
        let actions = ACTION_COUNT + EXTRA_CATALOG.len();
        Self {
            keys: Vec::with_capacity(256),
            presses: Vec::new(),
            filtered: Vec::with_capacity(256),
            pool_filtered: Vec::with_capacity(256),
            counter_filtered: Vec::with_capacity(256),
            current: ActionValues(Vec::with_capacity(actions)),
            previous: ActionValues(Vec::with_capacity(actions)),
            writes: Vec::with_capacity(actions * 2),
            controls: controls::Controls::default(),
        }
    }
}

#[derive(Default)]
struct PoolPlacement { active: bool, key_was: bool }

impl PoolPlacement {
    fn update(&mut self, table: bool, aiming: bool, key: bool) -> bool {
        let pressed = key && !self.key_was;
        self.key_was = key;
        if !table || aiming { self.active = false; }
        else if pressed { self.active = !self.active; }
        self.active
    }
}

fn pool_placement_pair(x: f32, y: f32) -> (f32, f32) {
    const EPSILON: f32 = 0.005;
    match (x == 0.0, y == 0.0) {
        (true, false) => (EPSILON, y),
        (false, true) => (x, EPSILON),
        _ => (x, y),
    }
}

fn transitions(previous: &mut ActionValues, current: &mut ActionValues, writes: &mut Vec<(u32, f32)>) {
    writes.clear();
    writes.extend_from_slice(&current.0);
    writes.extend(previous.0.iter().filter(|(hash, _)| current.get(hash).is_none()).map(|&(hash, _)| (hash, 0.0)));
    std::mem::swap(previous, current);
}

fn update() {
    thread_local! {
        static SCRATCH: std::cell::RefCell<FrameScratch> = std::cell::RefCell::new(FrameScratch::default());
    }
    SCRATCH.with(|scratch| {
        if let Ok(mut scratch) = scratch.try_borrow_mut() { update_with_scratch(&mut scratch); }
    });
}

fn update_with_scratch(scratch: &mut FrameScratch) {
    let base = BASE.load(Ordering::Acquire);
    if base == 0 { return; }
    let (contexts, count) = contexts_at_input_tick(base);
    scratch.controls.tick(base);
    if !act(scratch, &contexts[..count]) { return; }
    // SAFETY: the hash-checked title API accepts a registered action and finite value.
    let set: unsafe extern "system" fn(u32, u32, f32) -> bool = unsafe { std::mem::transmute(base + SET_ACTION) };
    for &(hash, value) in &scratch.writes {
        for group in [0, 1, 2] {
            // SAFETY: called on the title input thread with its own action hash.
            unsafe { set(group, hash, value); }
        }
    }
}

/// Works out what the keyboard and the mouse do on this input tick under the title's `contexts`, and leaves in
/// `scratch.writes` the actions to set. `false`: nothing is known for this tick, and nothing is set.
fn act(scratch: &mut FrameScratch, contexts: &[u32]) -> bool {
    let call_present = contexts.contains(&0x376b_7fd9);
    larp_game::prompts::phone_call_context(call_present, true);
    let candidate = puzzle_from_contexts(contexts);
    let candidate_context = if candidate == mouse::PuzzleMode::None { 0 } else {
        contexts.iter().copied().find(|hash| puzzle_from_contexts(&[*hash]) == candidate).unwrap_or(0)
    };
    if candidate == mouse::PuzzleMode::None || !mouse::mouse_captured()
        || (puzzle_mode() != mouse::PuzzleMode::None && PUZZLE_CONTEXT.load(Ordering::Acquire) != candidate_context)
    {
        set_puzzle_mode(mouse::PuzzleMode::None, 0);
    }
    let FrameScratch { keys, presses: key_presses, filtered, pool_filtered, counter_filtered, current, previous, writes, controls } = scratch;
    let Some(allowed) = sample(&HOST, keys, key_presses) else { return false };
    let (buttons, dx, dy, wheel) = mouse::action_motion();
    let enabled = allowed && mouse::mnk_enabled();
    let arcade_selection = enabled && mouse::mouse_captured() && contexts.contains(&name_hash("OnFoot"))
        && contexts.contains(&0x3b23_f0a2) && contexts.contains(&0xf44a_b179)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    ARCADE_SELECTION_ACTIVE.store(arcade_selection, Ordering::Release);
    larp_game::prompts::arcade_selection_prompt(arcade_selection);
    let couch_tv = enabled && mouse::mouse_captured() && contexts.contains(&name_hash("OnFoot"))
        && contexts.contains(&0x93ed_4b55) && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    larp_game::prompts::couch_television_prompt(couch_tv);
    let now = super::now();
    if contexts.contains(&0x4f7f_8071) { CAMERA_VIEW_CONTEXT_AT.store(now.saturating_add(1), Ordering::Release); }
    if !contexts.contains(&name_hash("InVehicle")) || contexts.contains(&0x4418_df2d) || contexts.contains(&0xd60d_9673) {
        CAMERA_VIEW_CONTEXT_AT.store(0, Ordering::Release);
    }
    let camera_at = CAMERA_VIEW_CONTEXT_AT.load(Ordering::Acquire);
    larp_game::prompts::camera_view_prompt(enabled && camera_at != 0 && now.saturating_sub(camera_at - 1) <= 2_000_000);
    let tv_game_hit = if contexts.iter().any(|context| [0x947a_35e5, 0x929e_0a34].contains(context)) { 1u8 }
        else if contexts.iter().any(|context| [0xc8a2_cac4, 0xb8a7_0c2e, 0xa21d_5243].contains(context)) { 2 }
        else if contexts.iter().any(|context| [0xdd4d_bd7a, 0x7fb8_07a3].contains(context)) { 3 }
        else if contexts.contains(&0xdd1e_5fa9) { 4 }
        else { 0 };
    if tv_game_hit != 0 { ACTIVE_TV_GAME.store(tv_game_hit, Ordering::Release); }
    if !contexts.contains(&name_hash("OnFoot")) || contexts.contains(&0x93ed_4b55) || contexts.contains(&0x3b23_f0a2) {
        ACTIVE_TV_GAME.store(0, Ordering::Release);
    }
    let tv_game = if enabled && mouse::mouse_captured() && contexts.contains(&name_hash("OnFoot"))
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673)
    {
        ACTIVE_TV_GAME.load(Ordering::Acquire)
    } else { 0 };
    let video_game = tv_game == 1;
    VIDEO_GAME_ACTIVE.store(video_game, Ordering::Release);
    VIDEO_GAME_MENU_ACTIVE.store(video_game && contexts.contains(&0xfb6f_e25b), Ordering::Release);
    larp_game::prompts::video_game_mouse_prompt(video_game);
    let video_game_move = tv_game == 2;
    NEW_VIDEO_GAME_ACTIVE.store(video_game_move, Ordering::Release);
    NEW_VIDEO_GAME_MENU_ACTIVE.store(video_game_move && contexts.contains(&0xfb6f_e25b), Ordering::Release);
    if !video_game_move || contexts.iter().any(|context| [0xc8a2_cac4, 0xb8a7_0c2e].contains(context)) {
        TWIN_SHOOTER_ACTIVE.store(false, Ordering::Release);
    } else if contexts.contains(&0xa21d_5243) {
        TWIN_SHOOTER_ACTIVE.store(true, Ordering::Release);
    }
    larp_game::prompts::video_game_move_prompt(video_game_move);
    larp_game::prompts::video_game_twin_prompt(video_game_move && (TWIN_SHOOTER_ACTIVE.load(Ordering::Acquire) || contexts.contains(&0xb8a7_0c2e)));
    let third_video_game = tv_game == 3;
    THIRD_VIDEO_GAME_ACTIVE.store(third_video_game, Ordering::Release);
    larp_game::prompts::third_video_game_prompt(third_video_game);
    THIRD_VIDEO_GAME_MENU_ACTIVE.store(third_video_game && contexts.contains(&0xfb6f_e25b), Ordering::Release);
    let fourth_video_game = tv_game == 4;
    FOURTH_VIDEO_GAME_ACTIVE.store(fourth_video_game, Ordering::Release);
    larp_game::prompts::fourth_video_game_prompt(fourth_video_game);
    if contexts.contains(&0xb20a_18ce) { PHONE_QE_CONTEXT_AT.store(now.saturating_add(1), Ordering::Release); }
    if !contexts.contains(&0x908c_e3b8) || contexts.contains(&0x4418_df2d) || contexts.contains(&0xd60d_9673) { PHONE_QE_CONTEXT_AT.store(0, Ordering::Release); }
    let phone_qe_at = PHONE_QE_CONTEXT_AT.load(Ordering::Acquire);
    let phone_qe = enabled && mouse::mouse_captured() && contexts.contains(&0x908c_e3b8)
        && phone_qe_at != 0 && now.saturating_sub(phone_qe_at - 1) <= 300_000;
    PHONE_QE_ACTIVE.store(phone_qe, Ordering::Release);
    let phone_qe_prompt = enabled && mouse::mouse_captured() && contexts.contains(&0x908c_e3b8)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    larp_game::prompts::phone_qe_prompt(phone_qe_prompt);
    if contexts.contains(&0x0f1b_373c) { MENU_QEF_CONTEXT_AT.store(now.saturating_add(1), Ordering::Release); }
    if !contexts.contains(&name_hash("OnFoot")) || contexts.contains(&0x4418_df2d) || contexts.contains(&0xd60d_9673) { MENU_QEF_CONTEXT_AT.store(0, Ordering::Release); }
    let menu_qef_at = MENU_QEF_CONTEXT_AT.load(Ordering::Acquire);
    let menu_qef = enabled && mouse::mouse_captured() && menu_qef_at != 0 && now.saturating_sub(menu_qef_at - 1) <= 300_000;
    MENU_QEF_ACTIVE.store(menu_qef, Ordering::Release);
    if contexts.contains(&0x836f_4ab0) { CONTEXT_R_CONTEXT_AT.store(now.saturating_add(1), Ordering::Release); }
    if !contexts.contains(&name_hash("OnFoot")) || contexts.contains(&0x4418_df2d) || contexts.contains(&0xd60d_9673) { CONTEXT_R_CONTEXT_AT.store(0, Ordering::Release); }
    let context_r_at = CONTEXT_R_CONTEXT_AT.load(Ordering::Acquire);
    let context_r = enabled && mouse::mouse_captured() && context_r_at != 0 && now.saturating_sub(context_r_at - 1) <= 300_000;
    CONTEXT_R_ACTIVE.store(context_r, Ordering::Release);
    if contexts.contains(&0x313f_c4c4) { SERVE_CONTEXT_AT.store(now.saturating_add(1), Ordering::Release); }
    if !contexts.contains(&name_hash("OnFoot")) || contexts.contains(&0x4418_df2d) || contexts.contains(&0xd60d_9673) { SERVE_CONTEXT_AT.store(0, Ordering::Release); }
    let serve_at = SERVE_CONTEXT_AT.load(Ordering::Acquire);
    let serving = enabled && mouse::mouse_captured() && serve_at != 0 && now.saturating_sub(serve_at - 1) <= 300_000;
    SERVE_ACTIVE.store(serving, Ordering::Release);
    let video_game_cards = video_game_move && contexts.contains(&0xfb6f_e25b);
    larp_game::prompts::video_game_cards_prompt(video_game_cards || (video_game && contexts.contains(&0xfb6f_e25b)));
    if contexts.contains(&0x8109_6616) { MOSQUITO_CONTEXT_AT.store(now.saturating_add(1), Ordering::Release); }
    let at = MOSQUITO_CONTEXT_AT.load(Ordering::Acquire);
    let mosquito = enabled && mouse::mouse_captured() && contexts.contains(&name_hash("OnFoot"))
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673)
        && at != 0 && now.saturating_sub(at - 1) <= 300_000;
    MOSQUITO_ACTIVE.store(mosquito, Ordering::Release);
    if mosquito {
        MOSQUITO_X.store((dx * 3.0).clamp(-1.0, 1.0).to_bits(), Ordering::Relaxed);
        MOSQUITO_Y.store((dy * 3.0).clamp(-1.0, 1.0).to_bits(), Ordering::Relaxed);
        if dx != 0.0 || dy != 0.0 { MOSQUITO_MOTION_AT.store(now.saturating_add(1), Ordering::Release); }
    } else {
        MOSQUITO_MOTION_AT.store(0, Ordering::Release);
        if contexts.contains(&0x4418_df2d) || contexts.contains(&0xd60d_9673) { MOSQUITO_CONTEXT_AT.store(0, Ordering::Release); }
    }
    let timed = enabled && mouse::mouse_captured() && controls.timed();
    larp_game::prompts::timed_mouse_prompt(timed);
    thread_local! { static TIMED_POSITION: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((0.0, 0.0)) }; }
    let timed_position = TIMED_POSITION.with(|position| {
        let (x, y) = position.get();
        let next = if timed { ((x + dx).clamp(-1.0, 1.0), (y + dy).clamp(-1.0, 1.0)) } else { (0.0, 0.0) };
        position.set(next);
        next
    });
    let pool_aim = enabled && mouse::mouse_captured() && contexts.contains(&0x58d7_da3c) && buttons & mouse::MB_RIGHT != 0;
    if POOL_AIMING.swap(pool_aim, Ordering::AcqRel) != pool_aim {
        mouse::pool_motion();
        crate::mousehook::clear_motion();
    }
    let seat = if enabled { crate::vehicle::seat() } else { crate::vehicle::Seat::None };
    let base_bindings = mouse::action_bindings();
    let menu = base_bindings.iter().find(|binding| binding.name == "input_veh_open_vehicle_menu");
    let claimed = |key: &KeyState| menu.is_some_and(|binding| binding.sources.iter().any(|&(sign, source)| {
        sign > 0.0 && matches!(source, Source::Key(vk) if mouse::bound_vk_held(&[*key], 0, vk))
    }));
    filtered.clear();
    let action_keys = if seat != crate::vehicle::Seat::None && keys.iter().any(&claimed) {
        filtered.extend(keys.iter().copied().filter(|key| !claimed(key)));
        filtered.as_slice()
    } else { keys.as_slice() };
    let Some(hashes) = HASHES.get() else { return false };
    let escape_held = mouse::bound_vk_held(keys, 0, 0x1b);
    let escape_pressed = key_presses.iter().any(|(key, _)| key.virtual_key == 0x1b);
    let scene = scene_at_input_tick(contexts, escape_held, escape_pressed);
    let safe_entry = enabled && contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0xad32_6389)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    SAFE_ENTRY.store(safe_entry, Ordering::Release);
    let paint_dialog = enabled && [name_hash("InVehicle"), 0x7685_ccab, 0xb0b2_2500, 0xd60d_9673]
        .iter().all(|hash| contexts.contains(hash));
    let foot_shop_dialog = enabled && contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0xd60d_9673)
        && (!contexts.iter().any(|hash| [0x7685_ccab, 0xb0b2_2500].contains(hash)));

    let paint_type = enabled && scene == Scene::Wardrobe && contexts.contains(&name_hash("InVehicle"))
        && contexts.contains(&0xed4a_bc4c) && !contexts.contains(&0xd60d_9673);
    larp_game::prompts::paint_shop_prompts(paint_dialog || foot_shop_dialog, paint_type);
    let menu = enabled && contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    let vehicle_menu = menu && contexts.contains(&name_hash("InVehicle"));
    let frontend_menu = vehicle_menu;
    let foot_frontend = menu && contexts.contains(&name_hash("OnFoot"));
    let call_menu = menu && call_present && (vehicle_menu || contexts.contains(&name_hash("OnFoot")));
    FRONTEND_MENU_MODE.store(if frontend_menu { 1 } else if foot_frontend { 3 } else if call_menu { 2 } else { 0 }, Ordering::Release);
    larp_game::prompts::frontend_menu_controls(frontend_menu || foot_frontend || call_menu, frontend_menu || foot_frontend);
    let foot_radio = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"))
        && contexts.contains(&0x2fa3_a5a7)
        && !contexts.iter().any(|context| matches!(*context, 0x4418_df2d | 0xd60d_9673));
    FOOT_RADIO_MENU.store(foot_radio, Ordering::Release);
    larp_game::prompts::foot_radio_menu_prompt(foot_radio);
    static AUDIO_PROMPT_UNTIL: AtomicU64 = AtomicU64::new(0);
    let now = super::now();
    let in_vehicle = enabled && contexts.contains(&name_hash("InVehicle"))
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    if scene == Scene::VehicleAudio {
        AUDIO_PROMPT_UNTIL.store(now + 300_000, Ordering::Relaxed);
    } else if !in_vehicle || scene != Scene::Normal {
        AUDIO_PROMPT_UNTIL.store(0, Ordering::Relaxed);
    }
    larp_game::prompts::vehicle_audio_transition_prompt(in_vehicle && now < AUDIO_PROMPT_UNTIL.load(Ordering::Relaxed));
    thread_local! { static MEDITATION_POSITION: std::cell::Cell<(f32, f32)> = const { std::cell::Cell::new((0.0, 0.0)) }; }
    let meditation_position = MEDITATION_POSITION.with(|position| {
        let (x, y) = position.get();
        let next = if enabled && scene == Scene::Meditation { ((x + dx).clamp(-1.0, 1.0), (y + dy).clamp(-1.0, 1.0)) } else { (0.0, 0.0) };
        position.set(next);
        next
    });
    let puzzle = if enabled && mouse::mouse_captured() { candidate } else { mouse::PuzzleMode::None };
    set_puzzle_mode(puzzle, if puzzle == mouse::PuzzleMode::None { 0 } else { candidate_context });
    thread_local! {
        static FOCUS_SEEN: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
        static FOCUS_LATCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    let focus_context = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"));
    let target = focus_context && controls.focus_target();
    let focus = FOCUS_SEEN.with(|seen| FOCUS_LATCH.with(|held| {
        let now = Instant::now();
        if !focus_context { seen.set(None); held.set(false); return false; }
        if target { seen.set(Some(now)); }
        if buttons & mouse::MB_RIGHT == 0 { held.set(false); }
        else if seen.get().is_some_and(|at| now.saturating_duration_since(at) <= Duration::from_millis(300)) { held.set(true); }
        held.get()
    }));
    FOCUS_HELD.store(focus, Ordering::Release);
    larp_game::prompts::focus_mouse_prompt(focus_context && (target || focus));
    CURRENT_SCENE.store(scene as u8, Ordering::Release);
    larp_game::prompts::wardrobe_prompt(scene == Scene::Wardrobe && enabled);
    larp_game::prompts::shop_return_prompt(enabled && mouse::mouse_captured() && scene == Scene::OnFootShop
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673));
    larp_game::prompts::television_prompt(scene == Scene::Television && enabled);
    larp_game::prompts::television_view_prompt(scene == Scene::TelevisionView && enabled);
    larp_game::prompts::alarm_prompt(scene == Scene::Alarm && enabled);
    larp_game::prompts::bomb_placement_prompt(scene == Scene::BombPlacement && enabled);
    larp_game::prompts::nightclub_prompt(scene == Scene::Nightclub && enabled, buttons & mouse::MB_RIGHT != 0);
    let talk_choice = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"))
        && contexts.contains(&0xbf02_50a2);
    let dance_stop = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"))
        && contexts.contains(&0x4d5d_dfae);
    larp_game::prompts::context_interaction_prompts(talk_choice, dance_stop);
    larp_game::prompts::binocular_mouse_prompt(enabled && scene == Scene::Normal
        && contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0x632d_f0af));
    larp_game::prompts::contextual_ad_prompt(enabled && contexts.contains(&name_hash("OnFoot"))
        && contexts.contains(&0xbf02_50a2)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673));
    larp_game::prompts::browse_mouse_prompt(scene == Scene::Browse && enabled);
    larp_game::prompts::gym_space_prompt(scene == Scene::GymWorkout && enabled);
    larp_game::prompts::radar_location_prompt(scene == Scene::Radar && enabled);
    larp_game::prompts::vehicle_registration_prompt(scene == Scene::VehicleRegistration && enabled);
    larp_game::prompts::aircraft_prompts(enabled && seat == crate::vehicle::Seat::AircraftPilot && scene == Scene::Normal && !contexts.contains(&0x4418_df2d));
    let (bindings, _) = effective_bindings(scene, Arc::clone(&base_bindings), hashes);
    thread_local! {
        static POOL_PLACEMENT: std::cell::RefCell<PoolPlacement> = std::cell::RefCell::new(PoolPlacement::default());
    }
    let placing = POOL_PLACEMENT.with(|state| state.borrow_mut().update(
        enabled && mouse::mouse_captured() && contexts.iter().any(|hash| [0x58d7_da3c, 0xb452_c1da].contains(hash)),
        pool_aim,
        binding_value(&bindings, hashes, 769, keys, buttons) > 0.0,
    ));
    POOL_PLACING.store(placing, Ordering::Release);
    larp_game::prompts::pool_placement_prompt(placing);
    let counter_mouse = scene == Scene::GrappleCounter && target_binding(&bindings, hashes, 322)
        .is_some_and(|binding| binding.sources.contains(&(1.0, Source::Key(1))));
    larp_game::prompts::grapple_counter_prompt(enabled && counter_mouse);
    let meditation_defaults = scene == Scene::Meditation && [
        (697, &[(1.0, Source::Key(b'D')), (-1.0, Source::Key(b'A'))][..]),
        (698, &[(1.0, Source::Key(b'S')), (-1.0, Source::Key(b'W'))][..]),
        (699, &[(1.0, Source::Key(b'L')), (-1.0, Source::Key(b'J'))][..]),
        (700, &[(1.0, Source::Key(b'K')), (-1.0, Source::Key(b'I'))][..]),
        (707, &[(1.0, Source::Key(1))][..]), (708, &[(1.0, Source::Key(2))][..]),
    ].into_iter().all(|(index, expected)| target_binding(&bindings, hashes, index)
        .is_some_and(|binding| binding.sources == expected));
    larp_game::prompts::meditation_prompt(enabled && scene == Scene::Meditation && meditation_defaults);
    larp_game::prompts::paper_inspect_zoom_prompt(enabled && scene == Scene::PaperInspect);
    let now = super::now();
    let gym_enabled = enabled && mouse::mouse_captured() && gym_active(now);
    gym_values(&bindings, hashes, action_keys, buttons, gym_enabled, now);
    larp_game::prompts::minigame_trigger_prompt(minigame_mouse_trigger(&bindings, hashes, puzzle));
    let publication = match PROMPT_PUBLICATION.try_lock() {
        Ok(publication) => Some(publication),
        Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    };
    if let Some(mut publication) = publication {
        publication.update(scene, Arc::clone(&base_bindings), || {
            if !larp_game::prompts::update_action_keys(binding_prompts(&bindings, hashes)) { return false; }
            larp_game::prompts::phone_button_actions((scene == Scene::Phone).then_some([hashes[433], hashes[434], hashes[381], hashes[380]]));
            larp_game::prompts::photo_button_actions((scene == Scene::Photo).then_some([hashes[65], hashes[66], hashes[6], hashes[7], hashes[435], hashes[436], hashes[423], hashes[424]]));
            larp_game::prompts::vehicle_audio_actions((scene == Scene::VehicleAudio).then_some([hashes[393], hashes[443], hashes[444], hashes[450], hashes[799], hashes[800]]));
            larp_game::prompts::nightclub_keys((scene == Scene::Nightclub).then(|| nightclub_keys(&bindings, hashes)));
            larp_game::prompts::fishing_actions((scene == Scene::Fishing).then_some([hashes[658], hashes[659], hashes[660]]));
            let rotation = match scene { Scene::PaperInspect => Some([hashes[116], hashes[117]]), Scene::Browse => Some([hashes[6], hashes[7]]), _ => None };
            larp_game::prompts::inspect_rotation_actions(rotation);
            true
        });
    }
    let withdraw = enabled && mouse::mouse_captured() && contexts.contains(&0x099f_0fed) && controls.withdraw();
    let cash_prompt = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"))
        && contexts.contains(&0x099f_0fed) && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    larp_game::prompts::withdraw_prompt(withdraw || cash_prompt);
    let atm = enabled && contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0x7685_4af7)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    larp_game::prompts::atm_prompt(atm);
    let on_map = scene != Scene::Photo && crate::mapmouse::is_map_active();
    larp_game::prompts::map_menu_prompt(enabled && on_map);
    let map_events = on_map && crate::mapmouse::native_events_available();
    let world_mouse = mouse::mouse_captured() && !on_map && crate::mousehook::camera_live();
    let wheel_held = native_wheel(&bindings, hashes, action_keys, buttons);
    let wheel_active = crate::mousehook::is_radial_wheel_active() || (mouse::mouse_captured() && wheel_held);
    larp_game::prompts::wheel_heal_prompt(enabled && heal_prompt_context(scene, contexts, wheel_active, on_map));
    thread_local! {
        static PHOTO_DIALOG: std::cell::RefCell<PhotoDialogGate> = std::cell::RefCell::new(PhotoDialogGate::default());
        static FRONTEND_CONFIRM: std::cell::RefCell<PhotoDialogGate> = std::cell::RefCell::new(PhotoDialogGate::default());
        static LIST_CONFIRM: std::cell::RefCell<PhotoDialogGate> = std::cell::RefCell::new(PhotoDialogGate::default());
        static TRUNK_CANCEL: std::cell::RefCell<PhotoDialogGate> = std::cell::RefCell::new(PhotoDialogGate::default());
        static PHONE_TOGGLE: std::cell::RefCell<PhoneToggleGate> = std::cell::RefCell::new(PhoneToggleGate::default());
    }
    let allow_dialog_cancel = PHOTO_DIALOG.with(|gate| gate.borrow_mut().allow_cancel(matches!(scene, Scene::PhotoDialog | Scene::FrontendDialog), escape_held));
    let confirm_held = mouse::bound_vk_held(keys, 0, 0x20);
    let allow_dialog_confirm = FRONTEND_CONFIRM.with(|gate| gate.borrow_mut().allow_cancel(scene == Scene::FrontendDialog, confirm_held));
    let list_active = enabled && (contexts.contains(&0x495b_b41a) || contexts.contains(&0x099f_0fed))
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    let list_confirm = LIST_CONFIRM.with(|gate| gate.borrow_mut().allow_cancel(list_active, mouse::bound_vk_held(keys, buttons, 0x20)));
    LIST_CONFIRM_BLOCKED.store(!list_confirm, Ordering::Release);
    let trunk_menu = contexts.contains(&0x1daf_09ec) && contexts.contains(&0x495b_b41a);
    let trunk_cancel = TRUNK_CANCEL.with(|gate| gate.borrow_mut().allow_cancel(trunk_menu, mouse::bound_vk_held(keys, 0, b'R')));
    TRUNK_CANCEL_BLOCKED.store(!trunk_cancel, Ordering::Release);
    let phone = scene == Scene::Phone;
    let phone_amount = enabled && phone && mouse::mouse_captured() && !call_present
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) && controls.phone_amount();
    PHONE_AMOUNT_ACTIVE.store(phone_amount, Ordering::Release);
    PHONE_QE_ACTIVE.store(phone_qe || (phone_qe_prompt && !phone_amount), Ordering::Release);
    larp_game::prompts::phone_amount_prompt(phone_amount);
    let gallery_actions = if enabled && phone && contexts.contains(&0x908c_e3b8) { controls.gallery_menu() } else { None };
    let gallery_view = gallery_actions == Some([1, 1]);
    larp_game::prompts::gallery_view_prompt(gallery_view);
    let phone_home = phone && (contexts.contains(&0xeac5_f72d) || gallery_actions == Some([1, 0])) && !call_present
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    let incoming_call = incoming_phone_call(scene, contexts);
    let answer_value = binding_value(&bindings, hashes, 56, action_keys, buttons);
    larp_game::prompts::phone_call_context(call_present, answer_value > 0.0);
    let answer_allowed = larp_game::prompts::phone_call_answer_allowed();
    let hangup_ready = larp_game::prompts::phone_call_hangup_ready();
    let phone_key_held = answer_value > 0.0
        || (phone && [375, 387, 397, 426].into_iter().any(|index| binding_value(&bindings, hashes, index, keys, buttons) > 0.0));
    let phone_wait_release = PHONE_TOGGLE.with(|gate| gate.borrow_mut().update(phone, phone_key_held));
    thread_local! {
        static POOL: std::cell::RefCell<super::pool::Pool> = std::cell::RefCell::new(super::pool::Pool::new());
    }
    let pool_output = POOL.with(|pool| {
        let mut pool = pool.borrow_mut();
        if !pool_aim { pool.reset(); return None; }
        let (dx, dy) = mouse::pool_motion();
        let tip = mouse::bound_vk_held(action_keys, buttons, b'F') || mouse::bound_vk_held(action_keys, buttons, 0x20);
        Some(pool.step(super::pool::Frame { dx, dy, tip }, Instant::now()))
    });
    pool_filtered.clear();
    if pool_aim { pool_filtered.extend(action_keys.iter().copied().filter(|key| ![b'F', 0x20].contains(&key.virtual_key))); }
    let game_keys = if pool_aim { pool_filtered.as_slice() } else { action_keys };
    let autopilot = enabled && mouse::mouse_captured() && contexts.contains(&name_hash("InVehicle"))
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673) && controls.autopilot();
    let onfoot_shop = enabled && matches!(scene, Scene::Wardrobe | Scene::OnFootShop) && contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0xed4a_bc4c);
    let shop_confirm_active = enabled && contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0xed4a_bc4c)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    SHOP_RETURN_CONTEXT_ACTIVE.store(shop_confirm_active, Ordering::Release);
    let shop_unload = shop_confirm_active && controls.shop_unload();
    SHOP_UNLOAD_ACTIVE.store(shop_unload, Ordering::Release);
    larp_game::prompts::shop_unload_prompt(shop_unload);
    let vehicle_shop = enabled && contexts.contains(&name_hash("InVehicle")) && contexts.contains(&0xed4a_bc4c)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    let foot_shop = enabled && contexts.contains(&name_hash("OnFoot")) && contexts.contains(&0xed4a_bc4c)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    FOOT_SHOP.store(foot_shop, Ordering::Release);
    let ammo_refill = foot_shop && controls.state(hashes[448]) == 1;
    let outfit_save = foot_shop && contexts.contains(&0x7685_ccab) && !shop_unload && !ammo_refill;
    larp_game::prompts::shop_extra_prompts(foot_shop, ammo_refill, outfit_save);
    VEHICLE_SHOP.store(vehicle_shop || foot_shop, Ordering::Release);
    larp_game::prompts::vehicle_shop_controls(vehicle_shop || foot_shop);
    let shop_ad = (onfoot_shop || vehicle_shop) && (mouse::bound_vk_held(game_keys, 0, b'A') || mouse::bound_vk_held(game_keys, 0, b'D'));
    counter_filtered.clear();
    if scene == Scene::GrappleCounter {
        let counter_binding = target_binding(&bindings, hashes, 322);
        counter_filtered.extend(game_keys.iter().copied().filter(|key| !counter_binding.is_some_and(|binding| {
            binding.sources.iter().any(|&(sign, source)| sign > 0.0 && matches!(source, Source::Key(vk) if mouse::bound_vk_held(&[*key], 0, vk)))
        })));
    }
    let throw_active = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"))
        && controls.state(controls::THROW) == 2;
    let vehicle_arm = enabled && scene == Scene::Normal && contexts.contains(&name_hash("InVehicle"))
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673)
        && controls.state(controls::VEHICLE_ARM) > 0;
    larp_game::prompts::vehicle_arm_prompt(vehicle_arm);
    let view_menu = {
        static LAST: AtomicU64 = AtomicU64::new(0);
        let eligible = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"))
            && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
        if !eligible {
            LAST.store(0, Ordering::Relaxed);
            false
        } else {
            if contexts.contains(&0x0e6c_74b1) { LAST.store(now.saturating_add(1), Ordering::Relaxed); }
            let at = LAST.load(Ordering::Relaxed);
            at != 0 && now.saturating_sub(at - 1) <= 250_000
        }
    };
    let menu_scroll = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"))
        && contexts.contains(&0xb478_7757) && !contexts.contains(&0xbf42_2ddf)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    MENU_SCROLL_ACTIVE.store(menu_scroll, Ordering::Release);
    larp_game::prompts::view_menu_prompt(view_menu);
    larp_game::prompts::menu_scroll_prompt(menu_scroll);
    larp_game::prompts::computer_move_prompt(enabled && contexts.contains(&0xbf42_2ddf)
        && (contexts.contains(&0xf44a_b179) || contexts.contains(&0xb478_7757))
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673));
    // What the player's own binding of an action says, whatever this scene makes of it.
    let configured = |index| binding_value(&base_bindings, hashes, index, keys, buttons) > 0.0;
    current.0.clear();
    if enabled {
        for binding in bindings.iter() {
            let Some(hash) = resolved_hash(&binding.name, hashes) else { continue };
            if mosquito && [6, 7, 178, 179, 218, 224].into_iter().any(|index| Some(hash) == hashes.get(index).copied()) { continue; }
            if puzzle_action(puzzle, hash) || (pool_aim && [766, 767, 769, 770, 771].into_iter().any(|index| Some(hash) == hashes.get(index).copied())) { continue; }
            if placing && hashes.get(65..=70).is_some_and(|movement| movement.contains(&hash)) { continue; }
            if scene == Scene::GrappleCounter && [321, 322].into_iter().any(|index| Some(hash) == hashes.get(index).copied()) { continue; }
            if scene == Scene::Fishing && hashes.get(658..=660).is_some_and(|axes| axes.contains(&hash)) { continue; }
            // Shooting is exclusively supplied by the existing right-trigger path.
            if Some(hash) == hashes.get(51).copied() { continue; }
            if throw_active && buttons & mouse::MB_LEFT != 0
                && [53, 135, 152, 309, 310, 313, 314, 319, 320, 335, 689, 819]
                    .into_iter().any(|index| Some(hash) == hashes.get(index).copied()) { continue; }
            if vehicle_arm && (Some(hash) == hashes.get(306).copied()
                || (wheel != 0 && [36, 37, 466, 467].into_iter().any(|index| Some(hash) == hashes.get(index).copied()))) { continue; }
            if focus_context && Some(hash) == hashes.get(837).copied() && mouse::bound_vk_held(action_keys, buttons, b'X') { continue; }
            if seat != crate::vehicle::Seat::None && binding.name == "input_veh_open_vehicle_menu" { continue; }
            if !allow_dialog_cancel && Some(hash) == hashes.get(671).copied() { continue; }
            if !allow_dialog_confirm && Some(hash) == hashes.get(670).copied() { continue; }
            if scene == Scene::FrontendDialog && Some(hash) == hashes.get(674).copied() { continue; }
            if call_present {
                let index = if Some(hash) == hashes.get(56).copied() { 56 }
                    else if Some(hash) == hashes.get(839).copied() { 839 } else { usize::MAX };
                if let Some(value) = phone_call_action(index, answer_allowed, hangup_ready, answer_value) {
                    if value != 0.0 { current.insert(hash, value); }
                    continue;
                }
            }
            if [56, 375, 387, 397, 426].into_iter().any(|index| Some(hash) == hashes.get(index).copied()
                && phone_action_suppressed(index, phone, incoming_call, phone_wait_release)) { continue; }
            if foot_radio && [825, 826, 828, 829].into_iter().any(|index| Some(hash) == hashes.get(index).copied()) { continue; }
            if scene == Scene::VehicleAudio && [393, 443, 444, 450, 799, 800, 825, 826, 828, 829]
                .into_iter().any(|index| Some(hash) == hashes.get(index).copied()) { continue; }
            if shop_unload && mouse::bound_vk_held(game_keys, buttons, b'E') && Some(hash) == hashes.get(434).copied() { continue; }
            if shop_unload && mouse::bound_vk_held(game_keys, buttons, b'F') && Some(hash) == hashes.get(428).copied() { continue; }
            if shop_ad && [378, 379, 441, 442, 451].into_iter().any(|index| Some(hash) == hashes.get(index).copied()) { continue; }
            if arcade_selection && ((Some(hash) == hashes.get(61).copied() && mouse::bound_vk_held(game_keys, buttons, b'R'))
                || (Some(hash) == hashes.get(427).copied() && mouse::bound_vk_held(game_keys, buttons, 0x20))
                || (Some(hash) == hashes.get(394).copied() && mouse::bound_vk_held(game_keys, buttons, 0x1b))) { continue; }
            if (video_game_cards || (video_game && contexts.contains(&0xfb6f_e25b))) && [441, 442].into_iter().any(|index| Some(hash) == hashes.get(index).copied())
                && (mouse::bound_vk_held(game_keys, 0, b'A') || mouse::bound_vk_held(game_keys, 0, b'D')) { continue; }
            if video_game_cards && [401, 434].into_iter().any(|index| Some(hash) == hashes.get(index).copied())
                && mouse::bound_vk_held(game_keys, 0, b'E') { continue; }
            if phone_home && [400, 401, 433, 434].into_iter().any(|index| Some(hash) == hashes.get(index).copied()) { continue; }
            if phone_amount && [(431, 0x25), (432, 0x27)].into_iter().any(|(index, key)| Some(hash) == hashes.get(index).copied()
                && mouse::bound_vk_held(game_keys, 0, key)) { continue; }
            if video_game && Some(hash) == hashes.get(362).copied() && mouse::bound_vk_held(game_keys, 0, b'M') { continue; }
            if action_is_handled_natively(binding, hash, hashes) { continue; }
            if wheel_active && [13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 24, 36, 37].into_iter().any(|index| Some(hash) == hashes.get(index).copied()) { continue; }
            if flight_action_uses_pad(seat, hash, hashes) { continue; }
            if map_events && (Some(hash) == hashes.get(517).copied() || Some(hash) == hashes.get(519).copied()) { continue; }
            if world_mouse && scene != Scene::Radar && hashes.get(563..=581).is_some_and(|cursor| cursor.contains(&hash)) { continue; }
            let direct_look = crate::mousehook::active() && (Some(hash) == hashes.get(6).copied() || Some(hash) == hashes.get(7).copied());
            let action_buttons = gym_action_buttons(hash, hashes, if counter_mouse { buttons & !mouse::MB_LEFT } else { buttons }, gym_enabled);
            let binding_keys = if scene == Scene::GrappleCounter { counter_filtered.as_slice() } else { game_keys };
            let action_wheel = if scene == Scene::Fishing || (phone_home && [380, 381, 389, 414, 415, 429, 430, 435, 436, 437, 438]
                .into_iter().any(|index| Some(hash) == hashes.get(index).copied())) { 0 } else { wheel };
            let no_drag_motion = video_game_move
                && [820, 821].into_iter().any(|index| Some(hash) == hashes.get(index).copied());
            let action_dx = if direct_look || no_drag_motion || puzzle != mouse::PuzzleMode::None { 0.0 } else { dx };
            let action_dy = if direct_look || no_drag_motion || puzzle != mouse::PuzzleMode::None { 0.0 } else { dy };
            let mut value = if wheel_held && Some(hash) == hashes.get(560).copied() {
                evaluate_quick_equip_while_wheel_open(
                    binding, &bindings, hashes,
                    binding_keys, action_buttons, action_dx, action_dy, action_wheel,
                    action_keys, buttons,
                )
            } else {
                evaluate(binding, binding_keys, action_buttons, action_dx, action_dy, action_wheel)
            };
            if phone && [393, 443, 444, 450].into_iter().any(|index| Some(hash) == hashes.get(index).copied())
                && (mouse::bound_vk_held(game_keys, 0, 0x26) || mouse::bound_vk_held(game_keys, 0, 0x28)) { value = 0.0; }
            if !counter_mouse && [309, 310].into_iter().any(|index| Some(hash) == hashes.get(index).copied())
                && crate::vehicle::is_unarmed() == Some(true) && mouse::bound_vk_held(action_keys, buttons, 0x01) { value = 1.0; }
            if value != 0.0 { current.insert(hash, value); }
        }
    }
    if focus {
        for index in [52, 151, 307, 528, 684] {
            if let Ok(index) = current.0.binary_search_by_key(&hashes[index], |&(key, _)| key) { current.0.remove(index); }
        }
        for index in [96, 309, 310, 405, 837] { current.insert(hashes[index], 1.0); }
    }
    if vehicle_arm {
        static ARM_WHEEL_VALUE: AtomicU32 = AtomicU32::new(0);
        static ARM_WHEEL_UNTIL: AtomicU64 = AtomicU64::new(0);
        if wheel != 0 {
            let dir = -(wheel.signum() as f32);
            let prev_dir = f32::from_bits(ARM_WHEEL_VALUE.load(Ordering::Relaxed));
            let prev_until = ARM_WHEEL_UNTIL.load(Ordering::Relaxed);
            let base_time = if prev_dir == dir && prev_until > now { prev_until } else { now };
            let notches = u64::from((wheel.unsigned_abs() / 120).max(1));
            let until = base_time.saturating_add(420_000 * notches).min(now.saturating_add(1_260_000));
            ARM_WHEEL_VALUE.store(dir.to_bits(), Ordering::Relaxed);
            ARM_WHEEL_UNTIL.store(until, Ordering::Relaxed);
        }
        if now < ARM_WHEEL_UNTIL.load(Ordering::Relaxed) {
            current.insert(hashes[306], f32::from_bits(ARM_WHEEL_VALUE.load(Ordering::Relaxed)));
        }
    }
    if menu_scroll {
        for index in [397, 426] {
            if mouse::bound_vk_held(game_keys, buttons, b'R') {
                current.insert(hashes[index], 1.0);
            } else if let Ok(position) = current.0.binary_search_by_key(&hashes[index], |&(hash, _)| hash) {
                current.0.remove(position);
            }
        }
    }
    if couch_tv {
        current.only(hashes[427], mouse::bound_vk_held(game_keys, buttons, b'E'));
        if mouse::bound_vk_held(game_keys, buttons, b'R') { current.insert(hashes[426], 1.0); }
        else if mouse::bound_vk_held(game_keys, buttons, 0x1b) && let Ok(position) = current.0.binary_search_by_key(&hashes[426], |&(hash, _)| hash) { current.0.remove(position); }
        if mouse::bound_vk_held(game_keys, buttons, b'T') || wheel > 0 { current.insert(hashes[429], 1.0); }
        else if mouse::bound_vk_held(game_keys, buttons, 0x26) && let Ok(position) = current.0.binary_search_by_key(&hashes[429], |&(hash, _)| hash) { current.0.remove(position); }
        if wheel < 0 { current.insert(hashes[430], 1.0); }
        else if mouse::bound_vk_held(game_keys, buttons, 0x28) && let Ok(position) = current.0.binary_search_by_key(&hashes[430], |&(hash, _)| hash) { current.0.remove(position); }
        for (index, key) in [(431, b'Q'), (432, b'E')] {
            if mouse::bound_vk_held(game_keys, buttons, key) { current.insert(hashes[index], 1.0); }
        }
    }
    if arcade_selection {
        for (index, key) in [(425, 0x20), (426, b'R')] {
            if mouse::bound_vk_held(game_keys, buttons, key) { current.insert(hashes[index], 1.0); }
            else if let Ok(position) = current.0.binary_search_by_key(&hashes[index], |&(hash, _)| hash) { current.0.remove(position); }
        }
    }
    if TWIN_SHOOTER_ACTIVE.load(Ordering::Acquire) {
        if mouse::bound_vk_held(game_keys, buttons, b'R') { current.insert(hashes[755], 1.0); }
        else if let Ok(position) = current.0.binary_search_by_key(&hashes[755], |&(hash, _)| hash) { current.0.remove(position); }
        if mouse::bound_vk_held(game_keys, buttons, 0x04) { current.insert(hashes[756], 1.0); }
        else if let Ok(position) = current.0.binary_search_by_key(&hashes[756], |&(hash, _)| hash) { current.0.remove(position); }
    }
    if shop_unload && mouse::bound_vk_held(game_keys, buttons, b'E') { current.insert(hashes[428], 1.0); }
    if serving {
        if mouse::bound_vk_held(game_keys, buttons, b'E') { current.insert(hashes[764], 1.0); }
        else if mouse::bound_vk_held(game_keys, buttons, 0x08) && let Ok(position) = current.0.binary_search_by_key(&hashes[764], |&(hash, _)| hash) { current.0.remove(position); }
    }
    if context_r {
        if mouse::bound_vk_held(game_keys, buttons, b'R') { current.insert(hashes[426], 1.0); }
        else if mouse::bound_vk_held(game_keys, buttons, 0x1b) && let Ok(position) = current.0.binary_search_by_key(&hashes[426], |&(hash, _)| hash) { current.0.remove(position); }
    }
    if atm {
        for index in [396, 425] { current.also(hashes[index], mouse::bound_vk_held(game_keys, buttons, 0x20)); }
        for (index, key, old) in [(397, b'R', 0x1b), (426, b'R', 0x1b)] {
            if mouse::bound_vk_held(game_keys, buttons, key) { current.insert(hashes[index], 1.0); }
            else if mouse::bound_vk_held(game_keys, buttons, old) && let Ok(position) = current.0.binary_search_by_key(&hashes[index], |&(hash, _)| hash) { current.0.remove(position); }
        }
        if buttons & mouse::MB_LEFT != 0 { current.insert(hashes[114], 1.0); }
        else if let Ok(position) = current.0.binary_search_by_key(&hashes[114], |&(hash, _)| hash) { current.0.remove(position); }
        if !withdraw {
            if wheel > 0 { current.insert(hashes[439], 1.0); }
            else if wheel < 0 { current.insert(hashes[440], 1.0); }
        }
    }
    if menu_qef {
        for (index, key) in [(431, b'Q'), (432, b'E'), (425, b'F')] {
            current.also(hashes[index], mouse::bound_vk_held(game_keys, buttons, key));
        }
    }
    if phone_qe {
        for (index, key) in [(431, b'Q'), (432, b'E')] {
            if mouse::bound_vk_held(game_keys, buttons, key) { current.insert(hashes[index], 1.0); }
        }
    }
    if video_game && contexts.contains(&0xfb6f_e25b) {
        for (index, key) in [(425, b'F'), (426, b'B'), (431, b'A'), (431, b'Q'), (432, b'D'), (432, b'E')] {
            if mouse::bound_vk_held(game_keys, 0, key) { current.insert(hashes[index], 1.0); }
        }
    }
    if third_video_game && contexts.contains(&0xfb6f_e25b) {
        for (index, key) in [(425, b'F'), (426, b'B')] {
            if mouse::bound_vk_held(game_keys, 0, key) { current.insert(hashes[index], 1.0); }
        }
    }
    if video_game_cards {
        for (index, key) in [(425, 0x20), (428, b'E'), (426, b'R')] {
            if mouse::bound_vk_held(game_keys, 0, key) || (index == 426 && mouse::bound_vk_held(game_keys, 0, b'B')) { current.insert(hashes[index], 1.0); }
            else if let Ok(position) = current.0.binary_search_by_key(&hashes[index], |&(hash, _)| hash) { current.0.remove(position); }
        }
        for (index, key) in [(431, b'A'), (431, b'Q'), (432, b'D'), (432, b'E')] {
            if mouse::bound_vk_held(game_keys, 0, key) { current.insert(hashes[index], 1.0); }
        }
    }
    if enabled && wheel != 0 && tv_game != 0 && contexts.contains(&0xfb6f_e25b) {
        // The wheel is the default of these two as well.
        for index in [435, 436] { current.remove(hashes[index]); }
        for index in if wheel > 0 { [414, 439] } else { [415, 440] } { current.insert(hashes[index], 1.0); }
        current.insert(hashes[389], -(wheel.signum() as f32));
        current.insert(hashes[452], -(wheel.signum() as f32));
    }
    if onfoot_shop || vehicle_shop {
        for (index, key) in [(376, b'A'), (431, b'A'), (377, b'D'), (432, b'D')] {
            if mouse::bound_vk_held(game_keys, 0, key) { current.insert(hashes[index], 1.0); }
        }
    }
    if enabled && phone_home && wheel != 0 {
        let indices = if wheel > 0 { [382, 416, 431] } else { [383, 417, 432] };
        for index in indices { current.insert(hashes[index], 1.0); }
        current.insert(hashes[388], -(wheel.signum() as f32));
    }
    if enabled && scene == Scene::Wardrobe && contexts.contains(&name_hash("InVehicle"))
        && contexts.contains(&0xed4a_bc4c) && contexts.contains(&0xb0b2_2500) {
        for (index, key) in [(429, b'W'), (430, b'S'), (431, b'A'), (432, b'D'), (376, b'A'), (377, b'D')] {
            if mouse::bound_vk_held(game_keys, 0, key) { current.insert(hashes[index], 1.0); }
        }
    }
    if enabled && matches!(scene, Scene::SelectionMenu | Scene::OrderMenu) && wheel != 0 {
        let indices = if wheel > 0 { [429, 439] } else { [430, 440] };
        for index in indices { current.insert(hashes[index], 1.0); }
    }
    if enabled && scene == Scene::Nightclub && buttons & mouse::MB_RIGHT != 0 {
        let smoke = f32::from(mouse::bound_vk_held(action_keys, buttons, b'R'));
        let light = f32::from(buttons & mouse::MB_LEFT != 0);
        for (index, value) in [(397, smoke), (427, smoke), (396, light), (425, light)] {
            if value != 0.0 { current.insert(hashes[index], value); }
            else if let Ok(index) = current.0.binary_search_by_key(&hashes[index], |&(key, _)| key) { current.0.remove(index); }
        }
    }
    thread_local! {
        static SPRINT: std::cell::RefCell<SprintGesture> = std::cell::RefCell::new(SprintGesture::default());
        static SPRINT_EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
        static MAP_HELD: std::cell::Cell<[bool; 2]> = const { std::cell::Cell::new([false; 2]) };
    }
    let epoch = GESTURE_EPOCH.load(Ordering::Acquire);
    if SPRINT_EPOCH.with(|cached| cached.replace(epoch) != epoch) {
        SPRINT.with(|sprint| *sprint.borrow_mut() = SprintGesture::default());
    }
    if let Some(out) = pool_output {
        if out.aim_x != 0.0 { current.insert(hashes[770], out.aim_x); }
        if let Some([x, y]) = out.left {
            if x != 0.0 { current.insert(hashes[767], x); }
            if y != 0.0 { current.insert(hashes[766], y); }
        }
        if out.tip_hold || mouse::bound_vk_held(action_keys, buttons, b'F') || mouse::bound_vk_held(action_keys, buttons, 0x20) {
            current.insert(hashes[771], 1.0);
        }
    }
    if placing {
        let x = current.get(&hashes[767]).copied().unwrap_or(0.0);
        let y = current.get(&hashes[766]).copied().unwrap_or(0.0);
        let (x, y) = pool_placement_pair(x, y);
        if x != 0.0 { current.insert(hashes[767], x); }
        if y != 0.0 { current.insert(hashes[766], y); }
    }
    let value = |index: usize| hashes.get(index).and_then(|hash| current.get(hash)).copied().unwrap_or(0.0);
    let moving = value(65) != 0.0 || value(66) != 0.0 || value(70) - value(69) != 0.0 || value(68) - value(67) != 0.0;
    let sources = target_binding(&bindings, hashes, 48).map_or(&[][..], |binding| binding.sources.as_slice());
    if SPRINT.with(|s| s.borrow_mut().update(sources, key_presses, moving, enabled && !on_map)) {
        current.insert(hashes[48], 1.0);
    }
    let map_held = [517, 519].map(|index| map_events && enabled && target_binding(&bindings, hashes, index)
        .is_some_and(|binding| evaluate(binding, keys, 0, 0.0, 0.0, 0) > 0.0));
    let before = MAP_HELD.with(|held| held.replace(map_held));
    for (index, operation) in [crate::mapmouse::Operation::Waypoint, crate::mapmouse::Operation::Marker].into_iter().enumerate() {
        if map_held[index] && !before[index] { crate::mapmouse::queue_operation(operation, None); }
    }
    if video_game {
        if dx != 0.0 { current.insert(hashes[6], dx.clamp(-1.0, 1.0)); }
        if dy != 0.0 { current.insert(hashes[7], dy.clamp(-1.0, 1.0)); }
    }
    if video_game_move && !video_game_cards {
        let aspect = mouse::captured_aspect();
        let x = (f32::from_bits(NEW_GAME_AIM_X.load(Ordering::Relaxed)) + dx * 0.10).clamp(-aspect, aspect);
        let y = (f32::from_bits(NEW_GAME_AIM_Y.load(Ordering::Relaxed)) + dy * 0.10).clamp(-1.0, 1.0);
        NEW_GAME_AIM_X.store(x.to_bits(), Ordering::Relaxed);
        NEW_GAME_AIM_Y.store(y.to_bits(), Ordering::Relaxed);
    } else if !video_game_move {
        NEW_GAME_AIM_X.store(0.25f32.to_bits(), Ordering::Relaxed);
        NEW_GAME_AIM_Y.store(0.0f32.to_bits(), Ordering::Relaxed);
    }
    if enabled && scene == Scene::Meditation {
        // The mouse position and the bound keys (`meditation_action_699/700`) act together.
        for (index, position) in [(699, meditation_position.0), (700, meditation_position.1)] {
            let keys = current.get(&hashes[index]).copied().unwrap_or(0.0);
            current.insert(hashes[index], meditation_axis(position, keys));
        }
    }
    if timed { timed_actions(current, hashes, timed_position, buttons & mouse::MB_LEFT != 0); }
    if withdraw {
        if let Ok(position) = current.0.binary_search_by_key(&hashes[450], |&(hash, _)| hash) { current.0.remove(position); }
        for (index, pressed) in [(431, wheel < 0), (432, wheel > 0)] {
            if pressed { current.insert(hashes[index], 1.0); }
        }
        for (index, key) in [(431, 0x25), (432, 0x27)] {
            if wheel == 0 && mouse::bound_vk_held(game_keys, buttons, key) && let Ok(position) = current.0.binary_search_by_key(&hashes[index], |&(hash, _)| hash) { current.0.remove(position); }
        }
    }
    if enabled && contexts.contains(&0x579f_fac8) && contexts.contains(&0x4418_df2d)
        && !contexts.contains(&0xd60d_9673) && !contexts.contains(&0x376b_7fd9) && !on_map {
        let left = mouse::bound_vk_held(game_keys, buttons, b'A');
        let right = mouse::bound_vk_held(game_keys, buttons, b'D');
        for (index, active) in [(382, left), (416, left), (420, left), (383, right), (417, right), (421, right)] {
            if active { current.insert(hashes[index], 1.0); }
        }
        if left || right { current.insert(hashes[388], f32::from(right) - f32::from(left)); }
    }
    if autopilot && mouse::bound_vk_held(game_keys, buttons, b'R') {
        current.insert(hashes[172], 1.0);
    } else if autopilot && mouse::bound_vk_held(game_keys, buttons, 0x08) {
        if let Ok(position) = current.0.binary_search_by_key(&hashes[172], |&(hash, _)| hash) { current.0.remove(position); }
    }
    if shop_confirm_active && mouse::bound_vk_held(game_keys, buttons, b'R') { current.insert(hashes[426], 1.0); }
    if shop_confirm_active {
        let left = mouse::bound_vk_held(game_keys, buttons, b'A');
        let right = mouse::bound_vk_held(game_keys, buttons, b'D');
        if left || right {
            for index in [378, 379, 441, 442, 451] {
                if let Ok(position) = current.0.binary_search_by_key(&hashes[index], |&(hash, _)| hash) { current.0.remove(position); }
            }
            for (index, active) in [(376, left), (431, left), (377, right), (432, right)] {
                if active { current.insert(hashes[index], 1.0); }
            }
        }
    }
    if !trunk_cancel {
        for index in [397, 426] {
            if let Ok(position) = current.0.binary_search_by_key(&hashes[index], |&(hash, _)| hash) { current.0.remove(position); }
        }
    }
    if enabled && on_map {
        if mouse::bound_vk_held(game_keys, buttons, 0x20) { current.insert(hashes[523], 1.0); }
        else if mouse::bound_vk_held(game_keys, buttons, 0x10) && let Ok(position) = current.0.binary_search_by_key(&hashes[523], |&(hash, _)| hash) { current.0.remove(position); }
        let movement = [b'W', b'A', b'S', b'D'].into_iter().any(|key| mouse::bound_vk_held(game_keys, buttons, key));
        if movement {
            for index in [451, 452, 697, 698, 822, 823] {
                if let Ok(position) = current.0.binary_search_by_key(&hashes[index], |&(hash, _)| hash) { current.0.remove(position); }
            }
        }
        for (index, key) in [(429, b'W'), (430, b'S'), (521, b'A'), (522, b'D')] {
            if mouse::bound_vk_held(game_keys, buttons, key) { current.insert(hashes[index], 1.0); }
        }
    }
    #[cfg(windows)]
    {
        // The timed interaction follows whatever keys are bound to accelerate. With none of them
        // down nothing is written, so the trigger of a controller stays as it is.
        let accelerate = ACCELERATE.map(|index| hashes[index]);
        let held = accelerate.map(|hash| current.get(&hash).is_some_and(|value| *value > 0.0));
        if let Some(pressure) = vehicle_ring::pressure(held.contains(&true)) {
            for (hash, held) in accelerate.into_iter().zip(held) {
                if held { current.insert(hash, pressure); }
            }
        }
    }
    {
        let active = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"))
            && controls.dress(now);
        larp_game::prompts::dress_key_prompt(active);
        if active {
            if mouse::bound_vk_held(keys, buttons, b'R') { current.insert(hashes[532], 1.0); }
            else if mouse::bound_vk_held(keys, buttons, b'B') { current.remove(hashes[532]); }
        }
    }

    if gallery_view {
        for (index, key) in [(431, b'Q'), (432, b'E')] {
            current.also(hashes[index], mouse::bound_vk_held(keys, buttons, key));
        }
    }
    {
        let gallery_entry = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"))
            && !call_present && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673)
            && controls.gallery_entry();
        if larp_game::prompts::gallery_entry_active(gallery_entry) {
            let held = mouse::bound_vk_held(keys, buttons, b'T');
            current.also(hashes[58], held);
            if held { current.remove(hashes[56]); }
        }
    }
    if vehicle_shop || foot_shop {
        // Not the scene's own key for accepting: F has another meaning in a shop.
        current.only(hashes[425], mouse::bound_vk_held(keys, buttons, 0x20) || configured(425));
        current.also(hashes[426], mouse::bound_vk_held(keys, buttons, b'R'));
    }
    if foot_shop && wheel != 0 {
        *FRONTEND_MENU_NAV.lock().unwrap_or_else(|e| e.into_inner()) =
            (super::now() + 65_000, if wheel > 0 { super::UP } else { super::DOWN });
        for index in if wheel > 0 { [381, 414, 429, 439] } else { [380, 415, 430, 440] } { current.insert(hashes[index], 1.0); }
        current.insert(hashes[389], -(wheel.signum() as f32));
        current.insert(hashes[452], -(wheel.signum() as f32));
    }
    if frontend_menu || foot_frontend || call_menu {
        let select = mouse::bound_vk_held(keys, buttons, 0x20);
        current.also(hashes[396], select);
        if frontend_menu || foot_frontend {
            current.also(hashes[425], select);
            current.only(hashes[398], mouse::bound_vk_held(keys, buttons, b'R'));
            let navigation = if wheel > 0 { super::UP } else if wheel < 0 { super::DOWN } else { 0 };
            let mut scroll = FRONTEND_MENU_NAV.lock().unwrap_or_else(|e| e.into_inner());
            if navigation != 0 { *scroll = (super::now() + 65_000, navigation); }
            drop(scroll);
            if wheel != 0 {
                for index in if wheel > 0 { [381, 414, 429] } else { [380, 415, 430] } {
                    current.insert(hashes[index], 1.0);
                }
                current.insert(hashes[389], -(wheel.signum() as f32));
            }
        }
    } else if !foot_shop {
        *FRONTEND_MENU_NAV.lock().unwrap_or_else(|e| e.into_inner()) = (0, 0);
    }
    if paint_dialog || foot_shop_dialog {
        current.also(hashes[671], mouse::bound_vk_held(keys, buttons, b'R'));
    }

    {
        let destinations = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"))
            && !frontend_menu && !foot_frontend && !call_menu && controls.destinations();
        if larp_game::prompts::destination_bindings_active(destinations) {
            for (index, key) in [(428, b'E'), (427, b'R')] { current.only(hashes[index], mouse::bound_vk_held(keys, buttons, key)); }
            for (index, key) in [(425, b'F'), (426, 0x20)] { current.also(hashes[index], mouse::bound_vk_held(keys, buttons, key)); }
        }
    }
    if enabled && scene == Scene::GrappleCounter {
        let pressed = mouse::bound_vk_held(keys, buttons, b'X');
        for index in [89, 533, 312, 323, 324] { current.only(hashes[index], pressed); }
    }
    if safe_entry { current.also(hashes[650], mouse::bound_vk_held(keys, buttons, b'R')); }
    {
        let buddy = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"))
            && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673)
            && controls.state(hashes[701]) == 1;
        if larp_game::prompts::buddy_menu_bindings(buddy) {
            for (index, key) in [(701, 0x20), (702, b'E'), (705, b'R'), (704, b'F')] {
                current.only(hashes[index], mouse::bound_vk_held(keys, buttons, key));
            }
        }
    }
    if foot_shop && wheel != 0 {
        for index in [435, 436] { current.remove(hashes[index]); }
    }
    if outfit_save {
        let held = mouse::bound_vk_held(keys, buttons, b'F');
        current.also(hashes[428], held);
        if held { current.remove(hashes[425]); }
    }
    if ammo_refill {
        let held = mouse::bound_vk_held(keys, buttons, b'G');
        current.only(hashes[427], held);
        if held {
            for index in [425, 428] { current.remove(hashes[index]); }
        }
    }
    if enabled && contexts.contains(&0xb1f4_6ede) && contexts.contains(&0x495b_b41a) {
        current.only(hashes[425], mouse::bound_vk_held(keys, buttons, b'F') || configured(425));
    }
    {
        let shower = enabled && scene == Scene::Normal && contexts.contains(&name_hash("OnFoot"))
            && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673)
            && controls.shower();
        larp_game::prompts::shower_prompts(shower);
        if shower {
            if mouse::bound_vk_held(keys, buttons, b'R') {
                current.insert(hashes[426], 1.0);
            } else if mouse::bound_vk_held(keys, buttons, 0x1b) {
                current.remove(hashes[426]);
            }
        }
    }
    let ai_scan = enabled && contexts.contains(&0x7f93_b6f9)
        && !contexts.contains(&0x4418_df2d) && !contexts.contains(&0xd60d_9673);
    AI_SCAN_ACTIVE.store(ai_scan, Ordering::Release);
    larp_game::prompts::ai_scan_prompts(ai_scan);
    if ai_scan {
        if !phone_wait_release {
            if mouse::bound_vk_held(keys, buttons, b'T') {
                current.insert(hashes[426], 1.0);
            } else if mouse::bound_vk_held(keys, buttons, 0x1b) {
                current.remove(hashes[426]);
            }
        }
        if mouse::bound_vk_held(keys, buttons, 0x09) {
            for index in [2, 72, 73, 75, 126, 127, 128] {
                if let Ok(position) = current.0.binary_search_by_key(&hashes[index], |&(hash, _)| hash) {
                    current.0.remove(position);
                }
            }
        }
    }
    if talk_choice { current.also(hashes[532], mouse::bound_vk_held(keys, buttons, b'F')); }
    if dance_stop { current.also(hashes[650], mouse::bound_vk_held(keys, buttons, b'R')); }
    {
        thread_local! {
            static PHONE_QUICK_APP: std::cell::RefCell<PhoneQuickAppGate> = std::cell::RefCell::new(PhoneQuickAppGate::default());
        }
        let quick_app_available = enabled && scene == Scene::Normal && !phone && !call_present
            && !frontend_menu && !contexts.contains(&0xd60d_9673) && !controls.gallery_entry()
            && controls.state(controls::QUICK_APP) > 0;
        let t_held = mouse::bound_vk_held(keys, buttons, b'T');
        let (suppress_phone, pulse_phone, fire_quick_app) = PHONE_QUICK_APP.with(|gate| {
            gate.borrow_mut().update(quick_app_available, t_held, now)
        });
        if suppress_phone {
            if let Ok(position) = current.0.binary_search_by_key(&hashes[56], |&(hash, _)| hash) { current.0.remove(position); }
        } else if pulse_phone {
            current.insert(hashes[56], 1.0);
        }
        if fire_quick_app {
            current.insert(controls::QUICK_APP, 1.0);
        }
    }
    if !list_confirm {
        for index in [396, 425] {
            if let Ok(position) = current.0.binary_search_by_key(&hashes[index], |&(hash, _)| hash) { current.0.remove(position); }
        }
    }
    transitions(previous, current, writes);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meditation_bindings_are_scoped_to_the_active_scene() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let base: Vec<_> = [650, 697, 698, 699, 700, 707, 708].into_iter().map(|index| Binding {
            name: format!("action_{index}"), sources: parse_sources("none").unwrap(),
        }).collect();
        assert_eq!(scene_from_contexts(&[name_hash("OnFoot"), 0xf125_2c90]), Scene::Meditation);
        assert_ne!(scene_from_contexts(&[name_hash("OnFoot"), 0xf125_2c90, 0x4418_df2d]), Scene::Meditation);
        let bindings = scene_bindings(Scene::Meditation, &base, &hashes, &HashMap::new());
        for (index, expected) in [(650, "Backspace"), (697, "D, -A"), (698, "S, -W"), (699, "L, -J"), (700, "K, -I"), (707, "Mouse1"), (708, "Mouse2")] {
            assert_eq!(target_binding(&bindings, &hashes, index).unwrap().sources, parse_sources(expected).unwrap());
        }
        assert_eq!(scene_bindings(Scene::Normal, &base, &hashes, &HashMap::new()), base);
    }

    #[test]
    fn nightclub_keys_follow_the_scene_bindings_with_their_direction() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let base: Vec<_> = [426, 449, 450, 803, 804].into_iter().map(|index| Binding {
            name: format!("action_{index}"), sources: parse_sources("none").unwrap(),
        }).collect();
        let defaults = nightclub_keys(&scene_bindings(Scene::Nightclub, &base, &hashes, &HashMap::new()), &hashes);
        let k = |c: u8| Some(u32::from(c));
        assert_eq!(defaults, larp_game::prompts::NightclubKeys { cancel: Some(0x08), look: [k(b'1'), k(b'2'), k(b'3'), k(b'4')], pair: [k(b'Q'), k(b'E')] });
        // All five remapped, a negative direction written first: each direction keeps its key.
        let custom: HashMap<String, String> = [
            ("nightclub_action_426", "Tab"), ("nightclub_action_449", "Z, -X"), ("nightclub_action_450", "-V, C"),
            ("nightclub_action_803", "R"), ("nightclub_action_804", "F"),
        ].into_iter().map(|(a, b)| (a.to_owned(), b.to_owned())).collect();
        let remapped = nightclub_keys(&scene_bindings(Scene::Nightclub, &base, &hashes, &custom), &hashes);
        assert_eq!(remapped, larp_game::prompts::NightclubKeys { cancel: Some(0x09), look: [k(b'Z'), k(b'X'), k(b'C'), k(b'V')], pair: [k(b'R'), k(b'F')] });
        // Two keys on one action, or a direction with none, cannot be shown as one keycap.
        let custom: HashMap<String, String> = [("nightclub_action_426", "Tab, Backspace"), ("nightclub_action_449", "Z"), ("nightclub_action_803", "none")]
            .into_iter().map(|(a, b)| (a.to_owned(), b.to_owned())).collect();
        let odd = nightclub_keys(&scene_bindings(Scene::Nightclub, &base, &hashes, &custom), &hashes);
        assert_eq!((odd.cancel, odd.look[0], odd.look[1], odd.pair[0]), (None, k(b'Z'), None, None));
    }

    #[test]
    fn grapple_counter_uses_one_mouse_binding_only_in_its_scene() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let base: Vec<_> = [321, 322].into_iter().map(|index| Binding {
            name: format!("action_{index}"), sources: parse_sources("R").unwrap(),
        }).collect();
        assert_eq!(scene_from_contexts(&[name_hash("OnFoot"), 0x7b73_cede]), Scene::GrappleCounter);
        assert_ne!(scene_from_contexts(&[name_hash("OnFoot"), 0x7b73_cede, 0x4418_df2d]), Scene::GrappleCounter);
        let counter = scene_bindings(Scene::GrappleCounter, &base, &hashes, &HashMap::new());
        for index in [321, 322] {
            assert_eq!(target_binding(&counter, &hashes, index).unwrap().sources, parse_sources("Mouse1").unwrap());
        }
        assert_eq!(binding_prompts(&counter, &hashes).into_iter().find(|(hash, _)| *hash == 322).unwrap().1, [0x1000]);
        assert_eq!(scene_bindings(Scene::Normal, &base, &hashes, &HashMap::new()), base);
        let custom = HashMap::from([("grapple_counter_action_322".into(), "B".into())]);
        let counter = scene_bindings(Scene::GrappleCounter, &base, &hashes, &custom);
        for index in [321, 322] {
            assert_eq!(target_binding(&counter, &hashes, index).unwrap().sources, parse_sources("B").unwrap());
        }
    }

    #[test]
    fn paper_inspection_r_preserves_document_and_pause_scenes() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let base = vec![Binding { name: "action_426".into(), sources: parse_sources("Esc").unwrap() }];
        assert_eq!(scene_from_contexts(&[name_hash("OnFoot"), 0x2582_3d28]), Scene::PaperInspect);
        assert_ne!(scene_from_contexts(&[name_hash("OnFoot"), 0x2582_3d28, 0x4418_df2d]), Scene::PaperInspect);
        let paper = scene_bindings(Scene::PaperInspect, &base, &hashes, &HashMap::new());
        assert_eq!(target_binding(&paper, &hashes, 426).unwrap().sources, parse_sources("R").unwrap());
        let document = scene_bindings(Scene::Document, &base, &hashes, &HashMap::new());
        assert_eq!(target_binding(&document, &hashes, 426).unwrap().sources, parse_sources("Tab").unwrap());
        assert_eq!(scene_bindings(Scene::Normal, &base, &hashes, &HashMap::new()), base);
    }

    #[test]
    fn paper_inspection_turns_with_the_mouse_and_the_keys() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let base: Vec<_> = [(116, "MouseX"), (117, "MouseY")].into_iter().map(|(index, sources)| Binding {
            name: format!("action_{index}"), sources: parse_sources(sources).unwrap(),
        }).collect();
        let paper = scene_bindings(Scene::PaperInspect, &base, &hashes, &HashMap::new());
        let [x, y] = [116, 117].map(|index| target_binding(&paper, &hashes, index).unwrap());
        let key = |virtual_key: u8| [KeyState { virtual_key, ..KeyState::default() }];
        // The mouse still turns the paper, as it does with the base bindings.
        assert_eq!(evaluate(x, &[], 0, 0.5, 0.0, 0), 0.5);
        assert_eq!(evaluate(y, &[], 0, 0.0, -0.25, 0), -0.25);
        // The scene's keys turn it too, each with its direction.
        for (binding, positive, negative) in [(x, b'L', b'J'), (y, b'K', b'I')] {
            assert_eq!(evaluate(binding, &key(positive), 0, 0.0, 0.0, 0), 1.0);
            assert_eq!(evaluate(binding, &key(negative), 0, 0.0, 0.0, 0), -1.0);
        }
        // The prompt side reads the keys after the mouse axis (`inspect_rotation_group`).
        let prompts: HashMap<_, _> = binding_prompts(&paper, &hashes).into_iter().collect();
        assert_eq!(prompts[&hashes[116]], [0x100a, u32::from(b'L'), u32::from(b'J')]);
        assert_eq!(prompts[&hashes[117]], [0x100b, u32::from(b'K'), u32::from(b'I')]);
        // A keys-only rebind is still possible.
        let custom = HashMap::from([("paper_inspect_action_116".to_owned(), "L, -J".to_owned())]);
        let keys_only = scene_bindings(Scene::PaperInspect, &base, &hashes, &custom);
        assert_eq!(evaluate(target_binding(&keys_only, &hashes, 116).unwrap(), &[], 0, 0.5, 0.0, 0), 0.0);
    }

    #[test]
    fn gym_release_decays_and_resets() {
        let state = AtomicU64::new(0);
        assert_eq!(gym_release(&state, true, true, 20), 1.0);
        assert_eq!(gym_release(&state, true, false, 30), 1.0);
        assert!((gym_release(&state, true, false, 175_030) - 0.5).abs() < 0.001);
        assert_eq!(gym_release(&state, true, false, 350_030), 0.0);
        assert_eq!(gym_release(&state, false, false, 350_040), 0.0);
    }

    #[test]
    fn ordering_and_gym_scenes_remain_scoped() {
        let contexts = [name_hash("OnFoot"), 0x495b_b41a];
        assert_eq!(gym_scene(Scene::Normal, &contexts, true), Scene::GymMenu);
        assert_eq!(gym_scene(Scene::Normal, &[contexts[0]], true), Scene::GymWorkout);
        assert_eq!(gym_scene(Scene::Normal, &contexts, false), Scene::Normal);
        assert_eq!(order_menu_scene(Scene::Normal, &contexts, true), Scene::OrderMenu);
        assert_eq!(order_menu_scene(Scene::Normal, &contexts, false), Scene::Normal);
    }

    #[test]
    fn pool_placement_tracks_the_key_and_keeps_single_axis_input() {
        let mut placement = PoolPlacement::default();
        assert!(!placement.update(true, false, false));
        assert!(placement.update(true, false, true));
        assert!(placement.update(true, false, false));
        assert_eq!(pool_placement_pair(0.0, -1.0), (0.005, -1.0));
        assert_eq!(pool_placement_pair(1.0, 0.0), (1.0, 0.005));
        assert_eq!(pool_placement_pair(0.0, 0.0), (0.0, 0.0));
        assert!(!placement.update(true, false, true));
        placement.update(true, false, false);
        assert!(placement.update(true, false, true));
        assert!(!placement.update(true, true, true));
        assert!(!placement.update(false, false, false));
    }

    #[test]
    fn every_catalog_default_parses() {
        for &(name, _, value, _, _) in CATALOG {
            assert!(parse_sources(value).is_ok(), "{name} = {value}");
        }
        for &(name, value) in EXTRA_CATALOG {
            assert!(parse_sources(value).is_ok(), "{name} = {value}");
            assert!(resolve(name, &[]).is_ok(), "{name}");
        }
    }

    #[test]
    fn additional_hashed_actions_resolve_without_a_numeric_enum_index() {
        assert_eq!(resolve("action_hash_c294bf44", &[]), Ok(0xc294_bf44));
        assert_eq!(resolve("input_camera_back", &[]), Ok(name_hash("input_camera_back")));
        assert!(resolve("action_hash_deadbeef", &[]).is_err());
        assert!(build(&HashMap::from([("action_hash_bad".into(), "A".into())])).is_err());
    }

    #[test]
    fn prompt_publication_is_independent_of_other_binding_cache_consumers() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let base = Arc::new(Vec::new());
        let mut published = PromptPublication::default();
        let mut count = 0;
        published.update(Scene::Normal, Arc::clone(&base), || { count += 1; true });
        let (_, changed) = effective_bindings(Scene::VehicleAudio, Arc::clone(&base), &hashes);
        assert!(changed);
        let (_, changed) = effective_bindings(Scene::VehicleAudio, Arc::clone(&base), &hashes);
        assert!(!changed);
        published.update(Scene::VehicleAudio, Arc::clone(&base), || { count += 1; true });
        published.update(Scene::VehicleAudio, Arc::clone(&base), || { count += 1; true });
        assert_eq!(count, 2);
        published.update(Scene::Normal, Arc::clone(&base), || { count += 1; false });
        published.update(Scene::Normal, Arc::clone(&base), || { count += 1; true });
        let updated = Arc::new(Vec::new());
        published.update(Scene::Normal, updated, || { count += 1; true });
        assert_eq!(count, 5);
    }

    #[test]
    fn requested_radio_flight_and_headlight_defaults_are_distinct() {
        for (index, name, value) in [
            (56, "input_phone", "T"),
            (52, "input_aim", "Mouse2"), (837, "action_837", "X"),
            (173, "input_veh_next_radio", "E"), (174, "input_veh_prev_radio", "Q"),
            (218, "input_veh_fly_roll_lr", "L, -J"), (224, "input_veh_fly_pitch_ud", "K, -I"),
            (524, "input_map_menu_rs", "R"), (851, "input_veh_headlight_next", "H"),
        ] {
            assert_eq!((CATALOG[index].0, CATALOG[index].2), (name, value));
        }
    }

    #[test]
    fn on_foot_shop_back_uses_backspace_without_changing_pause_menu() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let base = vec![Binding { name: "action_426".to_owned(), sources: parse_sources("Esc").unwrap() }];
        let contexts = [name_hash("OnFoot"), name_hash("NoPlayerControl"), name_hash("ShopCatalogue"), 0xed4a_bc4c];
        assert_eq!(scene_from_contexts(&contexts), Scene::OnFootShop);
        assert_eq!(scene_from_contexts(&[name_hash("OnFoot"), 0xed4a_bc4c]), Scene::OnFootShop);
        assert_eq!(name_hash("ShopCatalogue"), 0x7685_ccab);
        assert_eq!(scene_from_contexts(&[name_hash("OnFoot"), name_hash("ShopCatalogue")]), Scene::Wardrobe);
        assert_eq!(scene_from_contexts(&[name_hash("InVehicle"), name_hash("ShopCatalogue"), 0xed4a_bc4c]), Scene::Wardrobe);
        let mut pause = contexts.to_vec(); pause.push(0x4418_df2d);
        assert_eq!(scene_from_contexts(&pause), Scene::Normal);
        assert_eq!(scene_from_contexts(&[name_hash("OnFoot"), 0xed4a_bc4c, 0xd60d_9673]), Scene::Normal);
        assert_eq!(scene_from_contexts(&[name_hash("OnFoot"), 0xed4a_bc4c, 0xa31a_91f2]), Scene::LadderRepair);
        let shop = scene_bindings(Scene::OnFootShop, &base, &hashes, &HashMap::new());
        assert_eq!(target_binding(&shop, &hashes, 426).unwrap().sources, parse_sources("Backspace").unwrap());
        assert_eq!(binding_prompts(&shop, &hashes).into_iter().find(|(hash, _)| *hash == 426).unwrap().1, [0x08]);
        let wardrobe = scene_bindings(Scene::Wardrobe, &base, &hashes, &HashMap::new());
        assert_eq!(target_binding(&wardrobe, &hashes, 426).unwrap().sources, parse_sources("R").unwrap());
        assert_eq!(scene_bindings(Scene::Normal, &base, &hashes, &HashMap::new()), base);
    }

    #[test]
    fn ladder_repair_accept_uses_space_without_changing_regular_menus() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let base: Vec<Binding> = [396, 425].into_iter().map(|index| Binding { name: format!("action_{index}"), sources: parse_sources("Enter").unwrap() }).collect();
        assert_eq!(scene_from_contexts(&[name_hash("OnFoot"), 0xa31a_91f2]), Scene::LadderRepair);
        assert_eq!(scene_from_contexts(&[name_hash("OnFoot"), 0xa31a_91f2, 0x4418_df2d]), Scene::Normal);
        let repair = scene_bindings(Scene::LadderRepair, &base, &hashes, &HashMap::new());
        for index in [396, 425] {
            assert_eq!(target_binding(&repair, &hashes, index).unwrap().sources, parse_sources("Space").unwrap());
            assert_eq!(binding_value(&repair, &hashes, index, &[KeyState { virtual_key: 0x20, ..KeyState::default() }], 0), 1.0);
        }
        assert_eq!(scene_bindings(Scene::Normal, &base, &hashes, &HashMap::new()), base);
    }

    #[test]
    fn vehicle_registration_cancel_uses_backspace_without_changing_other_menus() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let base: Vec<Binding> = [(426, "Esc"), (433, "PageUp, Q"), (434, "E, PageDown")]
            .into_iter().map(|(index, source)| Binding { name: format!("action_{index}"), sources: parse_sources(source).unwrap() }).collect();
        let contexts = [name_hash("InVehicle"), 0x4d7a_068e, 0xed4a_bc4c];
        assert_eq!(scene_from_contexts(&contexts), Scene::VehicleRegistration);
        assert_eq!(scene_from_contexts(&[name_hash("InVehicle"), 0xed4a_bc4c]), Scene::VehicleRegistration);
        for context in [0x7b1e_4af5, 0x45ea_eb29, 0x4d7a_068e] {
            assert_eq!(scene_from_contexts(&[name_hash("InVehicle"), context]), Scene::Normal);
        }
        assert_eq!(scene_from_contexts(&[name_hash("InVehicle"), 0x4d7a_068e, 0xed4a_bc4c, 0x4418_df2d]), Scene::Normal);
        let bindings = scene_bindings(Scene::VehicleRegistration, &base, &hashes, &HashMap::new());
        assert_eq!(target_binding(&bindings, &hashes, 426).unwrap().sources, parse_sources("Backspace").unwrap());
        assert_eq!(binding_prompts(&bindings, &hashes).into_iter().find(|(hash, _)| *hash == 426).unwrap().1, [0x08]);
        assert_eq!(target_binding(&bindings, &hashes, 433).unwrap().sources, parse_sources("Q").unwrap());
        assert_eq!(target_binding(&bindings, &hashes, 434).unwrap().sources, parse_sources("E").unwrap());
        let prompts: BTreeMap<_, _> = binding_prompts(&bindings, &hashes).into_iter().collect();
        assert_eq!(prompts.get(&433), Some(&vec![u32::from(b'Q')]));
        assert_eq!(prompts.get(&434), Some(&vec![u32::from(b'E')]));
        assert_eq!(scene_bindings(Scene::Normal, &base, &hashes, &HashMap::new()), base);
    }

    #[test]
    fn radar_menu_uses_c_for_camera_and_only_q_for_markers() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let base: Vec<Binding> = [(1, "V"), (55, "C, B"), (61, "C"), (62, "C"), (63, "C"),
            (113, "C"), (134, "C"), (138, "V"), (362, "M"), (524, "R"), (854, "Q"), (855, "Tab")]
            .into_iter().map(|(index, source)| Binding { name: format!("action_{index}"), sources: parse_sources(source).unwrap() }).collect();
        assert_eq!(scene_from_contexts(&[name_hash("OnFoot"), 0x3053_af51]), Scene::Radar);
        assert_eq!(scene_from_contexts(&[name_hash("OnFoot")]), Scene::Normal);
        let radar = scene_bindings(Scene::Radar, &base, &hashes, &HashMap::new());
        let prompts: BTreeMap<_, _> = binding_prompts(&radar, &hashes).into_iter().collect();
        assert_eq!(prompts.get(&1), Some(&vec![u32::from(b'C')]));
        assert_eq!(prompts.get(&854), Some(&vec![u32::from(b'Q')]));
        assert_eq!(prompts.get(&855), Some(&Vec::new()));
        assert_eq!(prompts.get(&55), Some(&vec![u32::from(b'B')]));
        for index in [61, 62, 63, 113, 134] { assert_eq!(prompts.get(&index), Some(&Vec::new())); }
        assert_eq!(prompts.get(&138), Some(&vec![u32::from(b'V')]));
        assert_eq!(prompts.get(&362), Some(&vec![u32::from(b'M')]));
        assert_eq!(prompts.get(&524), Some(&vec![0x1000]));
        let c = KeyState { virtual_key: b'C', ..KeyState::default() };
        let q = KeyState { virtual_key: b'Q', ..KeyState::default() };
        let tab = KeyState { virtual_key: 0x09, ..KeyState::default() };
        assert_eq!(binding_value(&radar, &hashes, 1, &[c], 0), 1.0);
        assert_eq!(binding_value(&radar, &hashes, 854, &[q], 0), 1.0);
        assert_eq!(binding_value(&radar, &hashes, 855, &[tab], 0), 0.0);
        for index in [55, 61, 62, 63, 113, 134] { assert_eq!(binding_value(&radar, &hashes, index, &[c], 0), 0.0); }
        assert_eq!(scene_bindings(Scene::Normal, &base, &hashes, &HashMap::new()), base);
        let custom = HashMap::from([("radar_action_1".to_owned(), "N".to_owned())]);
        let rebound = scene_bindings(Scene::Radar, &base, &hashes, &custom);
        assert_eq!(target_binding(&rebound, &hashes, 1).unwrap().sources, parse_sources("N").unwrap());
        assert_eq!(target_binding(&rebound, &hashes, 134).unwrap().sources, parse_sources("C").unwrap());
    }

    #[test]
    fn photo_and_document_contexts_override_only_their_own_actions() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let base: Vec<Binding> = [6, 7, 56, 65, 66, 375, 387, 393, 397, 400, 401, 423, 424, 426, 427, 433, 434, 435, 436, 443, 444, 450, 517, 518, 519, 524, 670, 671, 778, 781, 825, 826, 828, 829]
            .into_iter().map(|index| Binding { name: format!("action_{index}"), sources: parse_sources("Backspace").unwrap() }).collect();
        assert_eq!(scene_from_contexts(&[name_hash("PhotoMode")]), Scene::Photo);
        assert_eq!(scene_from_contexts(&[name_hash("PhotoMode"), 0xd60d_9673]), Scene::PhotoDialog);
        assert_eq!(scene_from_contexts(&[name_hash("DocumentMenus")]), Scene::Document);
        assert_eq!(scene_from_contexts(&[0x908c_e3b8]), Scene::Phone);
        assert_eq!(scene_from_contexts(&[name_hash("InVehicle"), 0x2fa3_a5a7]), Scene::VehicleAudio);
        assert_eq!(scene_from_contexts(&[0x2fa3_a5a7]), Scene::Normal);
        let photo = scene_bindings(Scene::Photo, &base, &hashes, &HashMap::new());
        for (index, expected) in [(435, "Q"), (436, "E"), (65, "D, -A"), (66, "S, -W"),
            (423, "S, -W"), (424, "D, -A"), (6, "L, -J"), (7, "K, -I"),
            (517, "Space"), (518, "Esc"), (519, "R"), (524, "R")] {
            assert_eq!(target_binding(&photo, &hashes, index).unwrap().sources, parse_sources(expected).unwrap());
        }
        let document = scene_bindings(Scene::Document, &base, &hashes, &HashMap::new());
        assert_eq!(target_binding(&document, &hashes, 426).unwrap().sources, parse_sources("Tab").unwrap());
        let dialog = scene_bindings(Scene::PhotoDialog, &base, &hashes, &HashMap::new());
        assert_eq!(target_binding(&dialog, &hashes, 671).unwrap().sources, parse_sources("Esc").unwrap());
        let dialog = scene_bindings(Scene::FrontendDialog, &base, &hashes, &HashMap::new());
        assert_eq!(target_binding(&dialog, &hashes, 670).unwrap().sources, parse_sources("Space").unwrap());
        assert_eq!(target_binding(&dialog, &hashes, 671).unwrap().sources, parse_sources("Esc").unwrap());
        let prompts: BTreeMap<_, _> = binding_prompts(&dialog, &hashes).into_iter().collect();
        assert_eq!(prompts.get(&670), Some(&vec![0x20]));
        assert_eq!(prompts.get(&671), Some(&vec![0x1b]));
        let phone = scene_bindings(Scene::Phone, &base, &hashes, &HashMap::new());
        assert_eq!(target_binding(&phone, &hashes, 427).unwrap().sources, parse_sources("Tab").unwrap());
        for index in [375, 387, 397, 426] {
            assert_eq!(target_binding(&phone, &hashes, index).unwrap().sources, parse_sources("T").unwrap());
        }
        let phone_prompts: BTreeMap<_, _> = binding_prompts(&phone, &hashes).into_iter().collect();
        assert_eq!(phone_prompts.get(&426), Some(&vec![u32::from(b'T')]));
        assert_eq!(target_binding(&base, &hashes, 426).unwrap().sources, parse_sources("Backspace").unwrap());
        for (index, expected) in [(433, "WheelUp"), (434, "WheelDown"), (400, "WheelUp"), (401, "WheelDown")] {
            assert_eq!(target_binding(&phone, &hashes, index).unwrap().sources, parse_sources(expected).unwrap());
        }
        for index in [393, 450] {
            let binding = target_binding(&phone, &hashes, index).unwrap();
            assert_eq!(binding.sources, parse_sources("-Up, Down").unwrap());
            assert_eq!(binding_prompts(&phone, &hashes).into_iter().find(|(hash, _)| *hash == index as u32).unwrap().1, [0x26, 0x28]);
            let up = KeyState { virtual_key: 0x26, ..KeyState::default() };
            let down = KeyState { virtual_key: 0x28, ..KeyState::default() };
            assert_eq!(evaluate(binding, &[up], 0, 0.0, 0.0, 0), -1.0);
            assert_eq!(evaluate(binding, &[down], 0, 0.0, 0.0, 0), 1.0);
        }
        let vehicle = scene_bindings(Scene::VehicleAudio, &base, &hashes, &HashMap::new());
        assert_eq!(target_binding(&vehicle, &hashes, 450).unwrap().sources, parse_sources("WheelDown, -WheelUp").unwrap());
        for (index, key) in [(778, "F"), (781, "R")] {
            assert_eq!(target_binding(&vehicle, &hashes, index).unwrap().sources, parse_sources(key).unwrap());
        }
        assert_eq!(target_binding(&base, &hashes, 781).unwrap().sources, parse_sources("Backspace").unwrap());
        let vehicle_prompts: BTreeMap<_, _> = binding_prompts(&vehicle, &hashes).into_iter().collect();
        for (index, key) in [(778, b'F'), (781, b'R')] { assert_eq!(vehicle_prompts.get(&index), Some(&vec![u32::from(key)])); }
        let custom = HashMap::from([("vehicle_audio_action_781".to_owned(), "T".to_owned())]);
        let rebound = scene_bindings(Scene::VehicleAudio, &base, &hashes, &custom);
        assert_eq!(target_binding(&rebound, &hashes, 781).unwrap().sources, parse_sources("T").unwrap());
        for (index, expected) in [(825, "Mouse1"), (826, "Mouse2"), (828, "Mouse1"), (829, "Mouse2")] {
            assert_eq!(target_binding(&vehicle, &hashes, index).unwrap().sources, parse_sources(expected).unwrap());
        }
        let key = |virtual_key| KeyState { virtual_key, ..KeyState::default() };
        let left_down = vehicle_audio_pad(&vehicle, &hashes, &[], mouse::MB_LEFT, -1);
        assert_eq!(left_down.buttons, super::super::LEFT_SHOULDER);
        assert_eq!(left_down.right_y, -1.0);
        let right_up = vehicle_audio_pad(&vehicle, &hashes, &[], mouse::MB_RIGHT, 1);
        assert_eq!(right_up.buttons, RIGHT_SHOULDER);
        assert_eq!(right_up.right_y, 1.0);
        assert_eq!(vehicle_audio_pad(&vehicle, &hashes, &[key(0x09)], 0, 0), PadState::default());
        assert_eq!(target_binding(&base, &hashes, 426).unwrap().sources, parse_sources("Backspace").unwrap());
        assert_eq!(scene_bindings(Scene::Normal, &base, &hashes, &HashMap::new()), base);
        let custom = HashMap::from([("photo_action_435".to_owned(), "G".to_owned())]);
        let rebound = scene_bindings(Scene::Photo, &base, &hashes, &custom);
        assert_eq!(target_binding(&rebound, &hashes, 435).unwrap().sources, parse_sources("G").unwrap());
        let prompts: BTreeMap<_, _> = binding_prompts(&rebound, &hashes).into_iter().collect();
        assert_eq!(prompts.get(&435), Some(&vec![u32::from(b'G')]));
        assert_eq!(prompts.get(&517), Some(&vec![0x20]));
        assert_eq!(prompts.get(&519), Some(&vec![u32::from(b'R')]));
    }

    #[test]
    fn phone_toggle_requires_release_across_open_and_close() {
        let mut gate = PhoneToggleGate::default();
        assert!(!gate.update(false, true));
        assert!(gate.update(true, true));
        assert!(gate.update(true, true));
        assert!(!gate.update(true, false));
        assert!(!gate.update(true, true));
        assert!(gate.update(false, true));
        assert!(gate.update(false, true));
        assert!(!gate.update(false, false));
        assert!(!gate.update(false, true));
    }

    #[test]
    fn phone_call_routes_the_shared_binding_to_only_one_action() {
        assert_eq!(phone_call_action(56, true, false, 1.0), None);
        assert_eq!(phone_call_action(839, true, false, 1.0), Some(0.0));
        assert_eq!(phone_call_action(56, false, false, 1.0), Some(0.0));
        assert_eq!(phone_call_action(839, false, false, 1.0), Some(0.0));
        assert_eq!(phone_call_action(56, false, true, 1.0), Some(0.0));
        assert_eq!(phone_call_action(839, false, true, 1.0), Some(1.0));
        assert_eq!(phone_call_action(839, false, true, 0.0), Some(0.0));
        assert_eq!(phone_call_action(426, false, true, 1.0), None);
    }

    #[test]
    fn incoming_call_allows_phone_action_without_sending_phone_cancel() {
        let contexts = [0xeac5_f72d, 0x4ee8_38ec];
        assert!(incoming_phone_call(scene_from_contexts(&contexts), &contexts));
        assert!(!incoming_phone_call(Scene::Normal, &contexts));
        assert!(!incoming_phone_call(Scene::Phone, &[0xeac5_f72d]));
        assert!(!phone_action_suppressed(56, true, true, false));
        assert!(phone_action_suppressed(56, true, true, true));
        assert!(phone_action_suppressed(56, true, false, false));
        for index in [375, 387, 397, 426] {
            assert!(phone_action_suppressed(index, true, true, false));
            assert!(!phone_action_suppressed(index, true, false, false));
        }
    }

    #[test]
    fn photo_dialog_waits_for_the_opening_escape_to_be_released() {
        let now = Instant::now();
        let photo = name_hash("PhotoMode");
        let mut origin = PhotoDialogOrigin::default();
        assert_eq!(origin.classify(&[photo], true, true, now), Scene::Photo);
        assert_eq!(origin.classify(&[], false, false, now + Duration::from_millis(100)), Scene::Normal);
        assert_eq!(origin.classify(&[0xd60d_9673], false, false, now + Duration::from_millis(150)), Scene::PhotoDialog);
        assert_eq!(origin.classify(&[0xd60d_9673], false, false, now + Duration::from_secs(3)), Scene::PhotoDialog);
        assert_eq!(origin.classify(&[], false, false, now + Duration::from_secs(4)), Scene::Normal);
        assert_eq!(origin.classify(&[0xd60d_9673], false, false, now + Duration::from_secs(5)), Scene::Normal);
        let mut gate = PhotoDialogGate::default();
        assert!(!gate.allow_cancel(true, true));
        assert!(!gate.allow_cancel(true, true));
        assert!(!gate.allow_cancel(true, false));
        assert!(gate.allow_cancel(true, true));
        assert!(gate.allow_cancel(false, false));
    }

    #[test]
    fn frontend_dialog_follows_a_recent_menu_and_waits_for_confirm_release() {
        let now = Instant::now();
        let mut origin = FrontendDialogOrigin::default();
        assert_eq!(origin.classify(&[0x4418_df2d], Scene::Normal, now), Scene::Normal);
        assert_eq!(origin.classify(&[0xd60d_9673], Scene::Normal, now + Duration::from_millis(100)), Scene::FrontendDialog);
        assert_eq!(origin.classify(&[0xd60d_9673], Scene::Normal, now + Duration::from_secs(3)), Scene::FrontendDialog);
        assert_eq!(origin.classify(&[], Scene::Normal, now + Duration::from_secs(4)), Scene::Normal);
        assert_eq!(origin.classify(&[0xd60d_9673], Scene::Normal, now + Duration::from_secs(5)), Scene::Normal);
        assert_eq!(origin.classify(&[0x4418_df2d, 0xd60d_9673], Scene::PhotoDialog, now + Duration::from_secs(6)), Scene::PhotoDialog);
        let mut gate = PhotoDialogGate::default();
        assert!(!gate.allow_cancel(true, true));
        assert!(!gate.allow_cancel(true, false));
        assert!(gate.allow_cancel(true, true));
        assert!(gate.allow_cancel(false, false));
    }

    #[test]
    fn mouse_and_keyboard_sources_evaluate_independently() {
        let binding = Binding { name: "input_attack".into(), sources: parse_sources("Mouse1, Z").unwrap() };
        assert_eq!(evaluate(&binding, &[], 1, 0.0, 0.0, 0), 1.0);
        let key = KeyState { virtual_key: b'Z', ..KeyState::default() };
        // Both sources held, then each source released independently: either one
        // continues to hold the same action until both are released.
        assert_eq!(evaluate(&binding, &[key], 1, 0.0, 0.0, 0), 1.0);
        assert_eq!(evaluate(&binding, &[key], 0, 0.0, 0.0, 0), 1.0);
        assert_eq!(evaluate(&binding, &[], 1, 0.0, 0.0, 0), 1.0);
        assert_eq!(evaluate(&binding, &[], 0, 0.0, 0.0, 0), 0.0);
        let mut hashes = vec![0; 52];
        hashes[51] = name_hash("input_attack");
        assert!(fire_binding(std::slice::from_ref(&binding), &hashes, &[], 1));
        assert!(fire_binding(&[binding], &hashes, &[key], 0));
    }

    #[test]
    fn aircraft_bindings_feed_the_original_trigger_and_stick_layout() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let entries = [(178, "W"), (179, "S"), (182, "A"), (183, "D"), (218, "L, -J"),
            (219, "J"), (220, "L"), (224, "K, -I"), (225, "K"), (226, "I"), (230, "Space")];
        let bindings: Vec<_> = entries.into_iter().map(|(index, source)| Binding {
            name: format!("action_{index}"), sources: parse_sources(source).unwrap(),
        }).collect();
        let key = |vk| KeyState { virtual_key: vk, ..KeyState::default() };
        let pad = flight_pad(&bindings, &hashes, &[key(b'W'), key(b'J'), key(b'I'), key(b'A')], 0);
        assert_eq!(pad.right_trigger, 1.0);
        assert_eq!(pad.left_trigger, 0.0);
        assert_eq!((pad.left_x, pad.left_y), (-1.0, 1.0));
        assert_ne!(pad.buttons & X, 0);
        let pad = flight_pad(&bindings, &hashes, &[key(b'S'), key(b'L'), key(b'K'), key(b'D'), key(0x20)], 0);
        assert_eq!(pad.left_trigger, 1.0);
        assert_eq!(pad.right_trigger, 0.0);
        assert_eq!((pad.left_x, pad.left_y), (1.0, -1.0));
        assert_eq!(pad.buttons & (B | RIGHT_SHOULDER), B | RIGHT_SHOULDER);
        assert_eq!(flight_pad(&bindings, &hashes, &[], 0), PadState::default());
    }

    #[test]
    fn aircraft_throttle_does_not_write_unidentified_pitch_actions() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let bindings: Vec<_> = [178, 179, 227, 228, 229].into_iter().map(|index| Binding {
            name: format!("action_{index}"), sources: parse_sources(CATALOG[index].2).unwrap(),
        }).collect();
        let w = KeyState { virtual_key: b'W', ..KeyState::default() };
        let pad = flight_pad(&bindings, &hashes, &[w], 0);
        assert_eq!(pad.right_trigger, 1.0);
        assert_eq!((pad.left_x, pad.left_y, pad.right_x, pad.right_y), (0.0, 0.0, 0.0, 0.0));
        for index in [227, 228, 229] {
            assert_ne!(binding_value(&bindings, &hashes, index, &[w], 0), 0.0);
            assert!(FLIGHT_NATIVE_ACTIONS.contains(&index));
        }
        assert!(!FLIGHT_NATIVE_ACTIONS.contains(&66));
    }

    #[test]
    fn aircraft_yaw_does_not_write_unidentified_roll_axes() {
        use crate::vehicle::Seat;
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let bindings: Vec<_> = [182, 183, 218, 219, 220, 221, 222, 223].into_iter().map(|index| Binding {
            name: format!("action_{index}"), sources: parse_sources(CATALOG[index].2).unwrap(),
        }).collect();
        for (vk, yaw) in [(b'A', X), (b'D', B)] {
            let keys = [KeyState { virtual_key: vk, ..KeyState::default() }];
            let pad = flight_pad(&bindings, &hashes, &keys, 0);
            assert_ne!(pad.buttons & yaw, 0);
            assert_eq!((pad.left_x, pad.left_y), (0.0, 0.0));
            for index in [221, 222, 223] {
                assert_ne!(binding_value(&bindings, &hashes, index, &keys, 0), 0.0);
                assert!(flight_action_uses_pad(Seat::AircraftPilot, hashes[index], &hashes));
                assert!(!flight_action_uses_pad(Seat::Driver, hashes[index], &hashes));
            }
        }
        for (vk, expected) in [(b'J', -1.0), (b'L', 1.0)] {
            let keys = [KeyState { virtual_key: vk, ..KeyState::default() }];
            assert_eq!(flight_pad(&bindings, &hashes, &keys, 0).left_x, expected);
        }
        let mut previous = ActionValues::default();
        previous.insert(hashes[221], 1.0);
        let mut current = ActionValues::default();
        let mut writes = Vec::new();
        transitions(&mut previous, &mut current, &mut writes);
        assert_eq!(writes, [(hashes[221], 0.0)]);
    }

    #[test]
    fn wheel_opening_uses_open_action_and_named_alias_but_not_quick_equip() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let bindings = vec![
            Binding { name: "action_52".into(), sources: parse_sources("Mouse2").unwrap() },
            Binding { name: "action_74".into(), sources: parse_sources("Tab").unwrap() },
        ];
        let tab = KeyState { virtual_key: 0x09, ..KeyState::default() };
        assert!(native_wheel(&bindings, &hashes, &[tab], 2));
        assert!(native_wheel(&bindings, &hashes, &[tab], 0));
        assert!(!native_wheel(&bindings, &hashes, &[], 2));
        let quick_equip = vec![Binding {
            name: "action_560".into(),
            sources: parse_sources("Tab").unwrap(),
        }];
        assert!(!native_wheel(&quick_equip, &hashes, &[tab], 0));
        let extra = vec![Binding { name: "action_hash_c294bf44".into(), sources: parse_sources("Tab").unwrap() }];
        assert!(native_wheel(&extra, &hashes, &[tab], 0));
    }

    /// The actions `keys` hand to the title under their own hashes.
    fn handed_off(bindings: &[Binding], hashes: &[u32], keys: &[KeyState]) -> Vec<u32> {
        let wheel_held = native_wheel(bindings, hashes, keys, 0);
        bindings.iter().filter_map(|binding| {
            let hash = resolved_hash(&binding.name, hashes)?;
            if action_is_handled_natively(binding, hash, hashes) {
                return None;
            }
            let value = if wheel_held && Some(hash) == hashes.get(560).copied() {
                evaluate_quick_equip_while_wheel_open(
                    binding, bindings, hashes, keys, 0, 0.0, 0.0, 0, keys, 0,
                )
            } else {
                evaluate(binding, keys, 0, 0.0, 0.0, 0)
            };
            (value != 0.0).then_some(hash)
        }).collect()
    }

    fn quick_equip_value(
        bindings: &[Binding],
        hashes: &[u32],
        action_keys: &[KeyState],
        action_buttons: u32,
        dx: f32,
        dy: f32,
        wheel: i32,
        wheel_keys: &[KeyState],
        wheel_buttons: u32,
    ) -> f32 {
        let binding = bindings.iter().find(|binding| binding.name == "action_560").unwrap();
        evaluate_quick_equip_while_wheel_open(
            binding, bindings, hashes, action_keys, action_buttons, dx, dy, wheel,
            wheel_keys, wheel_buttons,
        )
    }

    /// On one key the title reads tap and hold from the shoulder button alone; it must not see
    /// Quick Equip pressed beside it for as long as the wheel is held open.
    #[test]
    fn quick_equip_on_the_wheels_own_key_stays_with_the_shoulder_button() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let bindings = vec![
            Binding { name: "action_74".into(), sources: parse_sources("Tab").unwrap() },
            Binding { name: "action_hash_c294bf44".into(), sources: parse_sources("Tab").unwrap() },
            Binding { name: "action_560".into(), sources: parse_sources("Tab, X").unwrap() },
        ];
        let tab = [KeyState { virtual_key: 0x09, ..KeyState::default() }];
        let x = [KeyState { virtual_key: b'X', ..KeyState::default() }];
        assert!(native_wheel(&bindings, &hashes, &tab, 0));
        assert!(handed_off(&bindings, &hashes, &tab).is_empty());
        // The independent second key still triggers Quick Equip while the wheel key is held.
        let tab_and_x = [tab[0], x[0]];
        assert_eq!(handed_off(&bindings, &hashes, &tab_and_x), [hashes[560]]);
        // Its second key is not the wheel's: there it is an action of its own.
        assert!(!native_wheel(&bindings, &hashes, &x, 0));
        assert_eq!(handed_off(&bindings, &hashes, &x), [hashes[560]]);
    }

    #[test]
    fn quick_equip_is_handed_to_the_title_when_the_wheel_is_rebound() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let bindings = vec![
            Binding { name: "action_74".into(), sources: parse_sources("J").unwrap() },
            Binding { name: "action_hash_c294bf44".into(), sources: parse_sources("J").unwrap() },
            Binding { name: "action_560".into(), sources: parse_sources("Tab").unwrap() },
        ];
        let tab = [KeyState { virtual_key: 0x09, ..KeyState::default() }];
        let j = [KeyState { virtual_key: b'J', ..KeyState::default() }];

        assert_eq!(handed_off(&bindings, &hashes, &tab), [hashes[560]]);
        assert!(!native_wheel(&bindings, &hashes, &tab, 0));
        assert!(native_wheel(&bindings, &hashes, &j, 0));
        // A separate Quick Equip key remains usable while the wheel key is held.
        let both = [tab[0], j[0]];
        assert_eq!(handed_off(&bindings, &hashes, &both), [hashes[560]]);
        let wheel_shoulder = |keys: &[KeyState]| {
            if native_wheel(&bindings, &hashes, keys, 0) { super::super::LEFT_SHOULDER } else { 0 }
        };
        assert_eq!(wheel_shoulder(&tab) & super::super::LEFT_SHOULDER, 0);
    }

    #[test]
    fn quick_equip_mouse_axis_remains_independent_while_wheel_key_is_held() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let bindings = vec![
            Binding { name: "action_74".into(), sources: parse_sources("Tab").unwrap() },
            Binding { name: "action_560".into(), sources: parse_sources("MouseX").unwrap() },
        ];
        let tab = [KeyState { virtual_key: 0x09, ..KeyState::default() }];

        assert!(native_wheel(&bindings, &hashes, &tab, 0));
        assert_eq!(quick_equip_value(&bindings, &hashes, &tab, 0, -0.5, 0.0, 0, &tab, 0), -0.5);
    }

    #[test]
    fn quick_equip_filters_wheel_key_but_preserves_signed_axis_source() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let bindings = vec![
            Binding { name: "action_74".into(), sources: parse_sources("Tab").unwrap() },
            Binding { name: "action_560".into(), sources: parse_sources("Tab, MouseX").unwrap() },
        ];
        let tab = [KeyState { virtual_key: 0x09, ..KeyState::default() }];

        assert!(native_wheel(&bindings, &hashes, &tab, 0));
        assert_eq!(quick_equip_value(&bindings, &hashes, &tab, 0, -0.5, 0.0, 0, &tab, 0), -0.5);
        assert_eq!(quick_equip_value(&bindings, &hashes, &tab, 0, 0.5, 0.0, 0, &tab, 0), 0.5);
    }

    #[test]
    fn quick_equip_uses_named_wheel_alias_sources_too() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let bindings = vec![
            Binding { name: "action_74".into(), sources: parse_sources("J").unwrap() },
            Binding { name: "action_hash_c294bf44".into(), sources: parse_sources("Tab").unwrap() },
            Binding { name: "action_560".into(), sources: parse_sources("Tab, X").unwrap() },
        ];
        let tab = KeyState { virtual_key: 0x09, ..KeyState::default() };
        let x = KeyState { virtual_key: b'X', ..KeyState::default() };

        assert!(native_wheel(&bindings, &hashes, &[tab], 0));
        assert_eq!(quick_equip_value(&bindings, &hashes, &[tab], 0, 0.0, 0.0, 0, &[tab], 0), 0.0);
        assert_eq!(quick_equip_value(&bindings, &hashes, &[tab, x], 0, 0.0, 0.0, 0, &[tab, x], 0), 1.0);
    }

    #[test]
    fn quick_equip_modifier_aliases_consume_only_the_shared_physical_side() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let left = KeyState { virtual_key: 0xA0, ..KeyState::default() };
        let right = KeyState { virtual_key: 0xA1, ..KeyState::default() };

        let wheel_left_quick_generic = vec![
            Binding { name: "action_74".into(), sources: vec![(1.0, Source::Key(0xA0))] },
            Binding { name: "action_560".into(), sources: vec![(1.0, Source::Key(0x10))] },
        ];
        assert_eq!(quick_equip_value(&wheel_left_quick_generic, &hashes, &[left], 0, 0.0, 0.0, 0, &[left], 0), 0.0);
        // LShift opens the wheel, but RShift remains an independent physical source.
        assert_eq!(quick_equip_value(&wheel_left_quick_generic, &hashes, &[left, right], 0, 0.0, 0.0, 0, &[left, right], 0), 1.0);

        let wheel_generic_quick_left = vec![
            Binding { name: "action_74".into(), sources: vec![(1.0, Source::Key(0x10))] },
            Binding { name: "action_560".into(), sources: vec![(1.0, Source::Key(0xA0))] },
        ];
        assert_eq!(quick_equip_value(&wheel_generic_quick_left, &hashes, &[left], 0, 0.0, 0.0, 0, &[left], 0), 0.0);

        for (wheel_vk, quick_vk, physical_vk) in [(0x11, 0xA3, 0xA3), (0x12, 0xA4, 0xA4)] {
            let bindings = vec![
                Binding { name: "action_74".into(), sources: vec![(1.0, Source::Key(wheel_vk))] },
                Binding { name: "action_560".into(), sources: vec![(1.0, Source::Key(quick_vk))] },
            ];
            let key = KeyState { virtual_key: physical_vk, ..KeyState::default() };
            assert_eq!(quick_equip_value(&bindings, &hashes, &[key], 0, 0.0, 0.0, 0, &[key], 0), 0.0);
        }
    }

    #[test]
    fn quick_equip_consumes_only_the_same_mouse_button_as_the_wheel() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let same_button = vec![
            Binding { name: "action_74".into(), sources: vec![(1.0, Source::Key(0x01))] },
            Binding { name: "action_560".into(), sources: vec![(1.0, Source::Key(0x01))] },
        ];
        assert_eq!(quick_equip_value(&same_button, &hashes, &[], mouse::MB_LEFT, 0.0, 0.0, 0, &[], mouse::MB_LEFT), 0.0);

        let different_button = vec![
            Binding { name: "action_74".into(), sources: vec![(1.0, Source::Key(0x01))] },
            Binding { name: "action_560".into(), sources: vec![(1.0, Source::Key(0x02))] },
        ];
        assert_eq!(quick_equip_value(&different_button, &hashes, &[], mouse::MB_RIGHT, 0.0, 0.0, 0, &[], mouse::MB_LEFT), 1.0);
    }

    #[test]
    fn quick_equip_uses_raw_wheel_keys_and_contextual_action_keys() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let bindings = vec![
            Binding { name: "action_74".into(), sources: vec![(1.0, Source::Key(0x10))] },
            Binding { name: "action_560".into(), sources: vec![(1.0, Source::Key(0x10))] },
        ];
        let left = KeyState { virtual_key: 0xA0, ..KeyState::default() };
        let right = KeyState { virtual_key: 0xA1, ..KeyState::default() };

        assert!(native_wheel(&bindings, &hashes, &[left], 0));
        // The context-filtered Quick Equip state contains RShift only; the raw wheel state
        // contains LShift only, so the independent RShift contribution must survive.
        assert_eq!(quick_equip_value(&bindings, &hashes, &[right], 0, 0.0, 0.0, 0, &[left], 0), 1.0);
    }

    #[test]
    fn inactive_wheel_alias_does_not_consume_an_independent_quick_equip_key() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let bindings = vec![
            Binding { name: "action_74".into(), sources: parse_sources("J").unwrap() },
            Binding { name: "action_hash_c294bf44".into(), sources: parse_sources("Tab, -X").unwrap() },
            Binding { name: "action_560".into(), sources: parse_sources("Tab").unwrap() },
        ];
        let j = KeyState { virtual_key: b'J', ..KeyState::default() };
        let tab = KeyState { virtual_key: 0x09, ..KeyState::default() };
        let x = KeyState { virtual_key: b'X', ..KeyState::default() };
        let keys = [j, tab, x];

        // J opens the wheel; Tab's named alias is cancelled by X and is not an active wheel source.
        assert!(native_wheel(&bindings, &hashes, &keys, 0));
        assert_eq!(quick_equip_value(&bindings, &hashes, &keys, 0, 0.0, 0.0, 0, &keys, 0), 1.0);
    }

    #[test]
    fn quick_equip_scroll_remains_independent_while_wheel_key_is_held() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let bindings = vec![
            Binding { name: "action_74".into(), sources: parse_sources("Tab").unwrap() },
            Binding { name: "action_560".into(), sources: vec![(1.0, Source::WheelUp)] },
        ];
        let tab = [KeyState { virtual_key: 0x09, ..KeyState::default() }];

        assert!(native_wheel(&bindings, &hashes, &tab, 0));
        assert_eq!(quick_equip_value(&bindings, &hashes, &tab, 0, 0.0, 0.0, 120, &tab, 0), 1.0);
    }

    #[test]
    fn wheel_navigation_uses_controller_stick_wheel_triggers_and_shoulder() {
        let hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        let entries = [(13, "MouseY"), (14, "MouseX"), (15, "E"), (16, "Q"),
            (17, "WheelUp"), (18, "WheelDown"), (19, "F"), (20, "Space"),
            (21, "R"), (22, "Backspace"), (24, "Mouse3"), (25, "F4")];
        let bindings: Vec<_> = entries.into_iter().map(|(index, source)| Binding {
            name: format!("action_{index}"), sources: parse_sources(source).unwrap(),
        }).collect();
        let e = KeyState { virtual_key: b'E', ..KeyState::default() };
        let pad = wheel_pad(&bindings, &hashes, &[e], 4, 0.6, -0.7, 0);
        assert_eq!((pad.right_x, pad.right_y), (0.6, -0.7));
        assert_eq!((pad.left_trigger, pad.right_trigger), (0.0, 0.0));
        assert_ne!(pad.buttons & RIGHT_SHOULDER, 0);
        let q = KeyState { virtual_key: b'Q', ..KeyState::default() };
        let pad = wheel_pad(&bindings, &hashes, &[q, e], 0, 0.0, 0.0, 0);
        assert_eq!((pad.left_trigger, pad.right_trigger), (0.0, 0.0));
        let pad = wheel_pad(&bindings, &hashes, &[], 0, 0.0, 0.0, -120);
        assert_eq!((pad.left_trigger, pad.right_trigger), (1.0, 0.0));
        let pad = wheel_pad(&bindings, &hashes, &[], 0, 0.0, 0.0, 120);
        assert_eq!((pad.left_trigger, pad.right_trigger), (0.0, 1.0));
        let pad = wheel_pad(&bindings, &hashes, &[], mouse::MB_LEFT, 0.0, 0.0, 0);
        assert_eq!((pad.left_trigger, pad.right_trigger), (0.0, 0.0));
        let pad = wheel_pad(&bindings, &hashes, &[], mouse::MB_RIGHT, 0.0, 0.0, 0);
        assert_eq!((pad.left_trigger, pad.right_trigger), (0.0, 0.0));
        let keys = [b'F', 0x20, b'R', 0x08].map(|virtual_key| KeyState { virtual_key, ..KeyState::default() });
        let pad = wheel_pad(&bindings, &hashes, &keys, 0, 0.0, 0.0, 0);
        assert_eq!(pad.buttons & (A | B | X | Y), A | B | X | Y);
    }

    #[test]
    fn released_actions_are_reset_once() {
        let mut previous = ActionValues::default();
        let mut current = ActionValues::default();
        let mut writes = Vec::new();
        current.insert(5, 1.0);
        transitions(&mut previous, &mut current, &mut writes);
        assert_eq!(writes, [(5, 1.0)]);
        current.0.clear();
        transitions(&mut previous, &mut current, &mut writes);
        assert_eq!(writes, [(5, 0.0)]);
        current.0.clear();
        transitions(&mut previous, &mut current, &mut writes);
        assert!(writes.is_empty());
    }

    #[test]
    fn contended_sample_defers_without_losing_double_taps() {
        let host = Mutex::new(HostInput::default());
        let mut keys = Vec::new();
        let mut presses = Vec::new();
        let now = Instant::now();
        let shift = KeyState { virtual_key: 0xa0, ..KeyState::default() };
        let mut locked = host.lock().unwrap();
        locked.publish_at(&[shift], true, now);
        locked.publish_at(&[], true, now + Duration::from_millis(40));
        locked.publish_at(&[shift], true, now + Duration::from_millis(100));
        locked.publish_at(&[], true, now + Duration::from_millis(140));
        assert_eq!(sample(&host, &mut keys, &mut presses), None);
        drop(locked);
        assert_eq!(sample(&host, &mut keys, &mut presses), Some(true));
        assert_eq!(keys, [shift]);
        assert_eq!(presses.len(), 2);
        assert!(SprintGesture::default().update(&[(1.0, Source::Key(0x10))], &presses, true, true));
        assert_eq!(sample(&host, &mut keys, &mut presses), Some(true));
        assert!(keys.is_empty());
        assert!(presses.is_empty());
    }

    #[test]
    fn contended_sample_then_release_clears_action_and_gamepad_readings() {
        use super::super as input;

        const CHILD: &str = "LARP_TEST_DIRECT_CONTENTION_CHILD";
        if std::env::var_os(CHILD).is_none() {
            use std::io::Write;
            let path = std::env::temp_dir().join(format!("larp-direct-contention-{}.ini", std::process::id()));
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).unwrap();
            write!(file, "enabled = 1\ninput_attack = Z\ninput_jump = Z\n").unwrap();
            drop(file);
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("modules::gameinput::actions::tests::contended_sample_then_release_clears_action_and_gamepad_readings")
                .arg("--exact").arg("--nocapture")
                .env(CHILD, "1").env("LARP_CONTROLS", "direct").env("LARP_CONTROLS_INI", &path)
                .output().unwrap();
            std::fs::remove_file(path).unwrap();
            assert!(result.status.success(), "{}\n{}", String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
            return;
        }

        struct IdleSource;
        impl input::Source for IdleSource {
            fn pad(&mut self, _: usize) -> Option<PadState> { None }
            fn keys(&mut self) -> Vec<KeyState> { Vec::new() }
            fn rumbler(&self) -> input::Rumbler { Box::new(|_, _, _| {}) }
        }

        let mut scratch = FrameScratch::default();
        let hub = input::Hub::new(Box::new(IdleSource));
        let physical = PadState { buttons: input::A, right_trigger: 0.4, left_x: -0.5, ..PadState::default() };
        let binding = Binding { name: "input_jump".into(), sources: parse_sources("Z").unwrap() };
        let hash = name_hash("input_jump");
        let mut hashes: Vec<u32> = (0..ACTION_COUNT as u32).collect();
        hashes[49] = hash;
        hashes[51] = name_hash("input_attack");
        assert!(HASHES.set(hashes).is_ok());
        assert!(mouse::controls_mode() == mouse::ControlsMode::Direct);
        mouse::set_test_capture(true);
        let key = KeyState { virtual_key: b'Z', ..KeyState::default() };
        let poll = |keys| {
            hub.state().poll(&hub.devices, [Some(physical), None, None, None], keys, false);
        };
        let output = || {
            let mut raw = std::ptr::null();
            assert_eq!(input::current_reading(&hub.object, input::GAMEPAD_KIND, &hub.devices[0], &mut raw), input::S_OK);
            let reading = raw.cast::<input::Reading>();
            let mut result = PadState::default();
            assert!(input::gamepad_state(reading, &mut result));
            input::reading_release(reading);
            result
        };

        poll(vec![key]);
        assert_eq!(sample(&HOST, &mut scratch.keys, &mut scratch.presses), Some(true));
        scratch.current.insert(hash, evaluate(&binding, &scratch.keys, 0, 0.0, 0.0, 0));
        transitions(&mut scratch.previous, &mut scratch.current, &mut scratch.writes);
        assert_eq!(scratch.writes, [(hash, 1.0)]);
        assert_eq!(output(), PadState { right_trigger: 1.0, ..physical });

        let locked = HOST.lock().unwrap();
        assert_eq!(sample(&HOST, &mut scratch.keys, &mut scratch.presses), None);
        drop(locked);
        poll(Vec::new());
        assert_eq!(output(), physical);
        assert_eq!(sample(&HOST, &mut scratch.keys, &mut scratch.presses), Some(true));
        scratch.current.0.clear();
        let value = evaluate(&binding, &scratch.keys, 0, 0.0, 0.0, 0);
        if value != 0.0 { scratch.current.insert(hash, value); }
        transitions(&mut scratch.previous, &mut scratch.current, &mut scratch.writes);
        assert_eq!(scratch.writes, [(hash, 0.0)]);

        poll(Vec::new());
        assert_eq!(output(), physical);
        assert_eq!(sample(&HOST, &mut scratch.keys, &mut scratch.presses), Some(true));
        scratch.current.0.clear();
        transitions(&mut scratch.previous, &mut scratch.current, &mut scratch.writes);
        assert!(scratch.writes.is_empty());

        let before = mouse::action_bindings();
        let other_thread = std::thread::spawn(mouse::action_bindings).join().unwrap();
        assert!(Arc::ptr_eq(&before, &other_thread));
        // A scanner can hold the new file for a while: waited out here, as this test is not about the save.
        let until = Instant::now() + Duration::from_secs(30);
        while let Err(error) = mouse::set_action_values(&[(51, "Mouse1".to_owned())]) {
            let held = ["(os error 5)", "(os error 32)", "(os error 33)"].iter().any(|code| error.contains(code));
            assert!(held && Instant::now() < until, "{error}");
            std::thread::sleep(Duration::from_millis(10));
        }
        let after = std::thread::spawn(mouse::action_bindings).join().unwrap();
        assert!(!Arc::ptr_eq(&before, &after));
        assert!(Arc::ptr_eq(&after, &mouse::action_bindings()));
        assert!(fire_binding(&before, HASHES.get().unwrap(), &[key], 0));
        assert!(!fire_binding(&after, HASHES.get().unwrap(), &[key], 0));
    }

    /// Runs `test` again in a process of its own, in the direct mode with `ini` as its settings; `true` in that process.
    fn in_direct_mode(test: &str, ini: &str) -> bool {
        const CHILD: &str = "LARP_TEST_DIRECT_FRAME_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let hashes = CATALOG.iter().enumerate()
                .map(|(index, (name, ..))| if name.starts_with("input_") { name_hash(name) } else { index as u32 }).collect();
            assert!(HASHES.set(hashes).is_ok());
            assert!(mouse::controls_mode() == mouse::ControlsMode::Direct);
            mouse::set_test_capture(true);
            return true;
        }
        let path = std::env::temp_dir().join(format!("larp-direct-frame-{}-{test}.ini", std::process::id()));
        std::fs::write(&path, format!("enabled = 1\n{ini}")).unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .arg(format!("modules::gameinput::actions::tests::{test}")).arg("--exact").arg("--nocapture")
            .env(CHILD, "1").env("LARP_CONTROLS", "direct").env("LARP_CONTROLS_INI", &path)
            .output().unwrap();
        // Left behind if a scanner still holds it.
        let _ = std::fs::remove_file(path);
        let out = String::from_utf8_lossy(&result.stdout);
        assert!(result.status.success() && out.contains("1 passed"), "{out}\n{}", String::from_utf8_lossy(&result.stderr));
        false
    }

    /// The title's input thread for [`in_direct_mode`]'s process.
    struct Frames { scratch: FrameScratch, title: std::rc::Rc<controls::tests::Title> }

    impl Frames {
        fn new() -> Self {
            // One control nobody asks for: a table without entries is no table.
            let title = controls::tests::Title::new(&[(1, 0, 0)]);
            Self { scratch: FrameScratch { controls: controls::tests::controls(&title), ..FrameScratch::default() }, title }
        }

        /// One input tick under `contexts` with `keys` held: what is written to the title, by the action's number.
        fn tick(&mut self, contexts: &[u32], keys: &[u8]) -> BTreeMap<usize, f32> {
            let keys: Vec<_> = keys.iter().map(|&key| KeyState { virtual_key: key, ..KeyState::default() }).collect();
            publish(&keys, true);
            self.scratch.controls.tick(controls::tests::BASE);
            assert!(act(&mut self.scratch, contexts));
            let hashes = HASHES.get().unwrap();
            self.scratch.writes.iter()
                .filter_map(|&(hash, value)| Some((hashes.iter().position(|&known| known == hash)?, value))).collect()
        }
    }

    #[test]
    fn a_control_of_the_title_turns_its_key_on() {
        if !in_direct_mode("a_control_of_the_title_turns_its_key_on", "") { return; }
        let vehicle = [name_hash("InVehicle")];
        let mut frames = Frames::new();
        assert_eq!(frames.tick(&vehicle, b"R").get(&172), None, "the title does not offer it");
        *frames.title.entries.borrow_mut() = vec![(1, 0, 0), (0x3d02_8483, 1, 0)];
        assert_eq!(frames.tick(&vehicle, b"R").get(&172), Some(&1.0));
        assert_eq!(frames.tick(&vehicle, b"").get(&172), Some(&0.0), "let go");
        assert_eq!(frames.tick(&vehicle, b"").get(&172), None);
    }

    /// `key` pulls the trigger through and then holds it during the timed vehicle interaction, each time it
    /// is pressed. Without it nothing is written, not even with `other` held, and a controller's trigger stays.
    #[cfg(windows)]
    fn times_the_vehicle(key: u8, other: &[u8]) {
        let vehicle = [name_hash("InVehicle"), 0xaaae_b6b5];
        let mut frames = Frames::new();
        let mut at = |time, keys: &[u8]| {
            vehicle_ring::set_time(time, true);
            let writes = frames.tick(&vehicle, keys);
            let held: Vec<_> = keys.iter().map(|&key| KeyState { virtual_key: key, ..KeyState::default() }).collect();
            let pad = direct_pad(&held, 0, crate::vehicle::Seat::Driver, true, false, (0.0, 0.0, 0));
            assert_eq!(pad.right_trigger, 0.0, "no key is a controller's trigger");
            ACCELERATE.map(|index| writes.get(&index).copied())
        };
        for start in [1_000, 2_000] {
            assert_eq!(at(start, &[]), [None; 2]);
            assert_eq!(at(start + 10, other), [None; 2]);
            assert_eq!(at(start + 20, &[key]), [Some(1.0); 2]);
            assert_eq!(at(start + 84, &[key]), [Some(1.0); 2]);
            assert_eq!(at(start + 85, &[key]), [Some(0.074); 2]);
            assert_eq!(at(start + 200, &[key]), [Some(0.074); 2]);
            assert_eq!(at(start + 210, &[]), [Some(0.0); 2], "let go");
        }
        vehicle_ring::set_time(10_000, false);
        for _ in 0..2 {
            let writes = frames.tick(&vehicle, &[key]);
            assert_eq!(ACCELERATE.map(|index| writes.get(&index).copied()), [Some(1.0); 2], "over");
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_accelerate_key_times_the_vehicle() {
        if !in_direct_mode("the_accelerate_key_times_the_vehicle", "") { return; }
        times_the_vehicle(b'W', &[UP]);
    }

    #[cfg(windows)]
    #[test]
    fn a_rebound_accelerate_key_times_the_vehicle() {
        if !in_direct_mode("a_rebound_accelerate_key_times_the_vehicle", "input_veh_accelerate = Up\ninput_veh_car_accelerate = Up\n") { return; }
        times_the_vehicle(UP, b"W");
    }

    /// The title's own table gives this context the ordinary phone key, so it is no phone that is open.
    #[test]
    fn the_phone_key_answers_with_and_without_the_phone_open() {
        if !in_direct_mode("the_phone_key_answers_with_and_without_the_phone_open", "") { return; }
        let mut frames = Frames::new();
        for phone in [None, Some(0xeac5_f72d)] {
            let contexts: Vec<_> = [name_hash("OnFoot"), 0x4ee8_38ec].into_iter().chain(phone).collect();
            frames.tick(&contexts, b"");
            let writes = frames.tick(&contexts, b"T");
            assert_eq!(writes.get(&56), Some(&1.0), "{phone:x?}");
            for cancel in [375, 387, 397, 426] { assert_eq!(writes.get(&cancel), None, "{phone:x?} {cancel}"); }
            frames.tick(&contexts, b"");
        }
        // An open phone without the call: the same key puts it away.
        let open = [name_hash("OnFoot"), 0xeac5_f72d];
        frames.tick(&open, b"");
        let writes = frames.tick(&open, b"T");
        assert_eq!(writes.get(&56), None);
        assert_eq!(writes.get(&375), Some(&1.0));
    }

    #[cfg(windows)]
    const UP: u8 = 0x26;
    const PAUSED: u32 = 0x4418_df2d;
    const SHOP: u32 = 0xed4a_bc4c;
    const SPACE: u8 = 0x20;
    const ENTER: u8 = 0x0d;

    /// A written 0 would cover the button of a controller that is in use beside the keyboard.
    #[test]
    fn no_scene_writes_an_action_whose_key_is_up() {
        if !in_direct_mode("no_scene_writes_an_action_whose_key_is_up", "") { return; }
        let hashes = HASHES.get().unwrap();
        let (foot, vehicle, dialog) = (name_hash("OnFoot"), name_hash("InVehicle"), 0xd60d_9673);
        let mut frames = Frames::new();
        // The controls of the destinations, of the companion's menu and of getting dressed.
        *frames.title.entries.borrow_mut() = [0xd596_cfb0, 0xfbd7_b3e6, 0x43db_f61f, 0x3085_88e6, hashes[701], hashes[448]].map(|hash| (hash, 1, 0))
            .into_iter().chain([(0x2eab_0795, 2, 0), (0x26a1_8f47, 1, 0), (0xf2bb_78bb, 12, 0), (0x360f_061b, 1, 0)]).collect();
        for contexts in [
            &[foot][..], &[vehicle], &[foot, PAUSED], &[vehicle, PAUSED], &[foot, SHOP], &[vehicle, SHOP], &[foot, SHOP, 0x7685_ccab],
            &[foot, dialog], &[vehicle, 0x7685_ccab, 0xb0b2_2500, dialog], &[foot, 0xad32_6389], &[foot, 0xbf02_50a2], &[foot, 0x4d5d_dfae],
            &[foot, 0xb1f4_6ede, 0x495b_b41a], &[foot, 0x7685_4af7], &[foot, 0x7f93_b6f9], &[foot, 0x93ed_4b55], &[foot, 0x0f1b_373c],
        ] {
            frames.tick(contexts, b"");
            assert!(frames.tick(contexts, b"").is_empty(), "{contexts:x?}");
        }
    }

    #[test]
    fn menus_and_shops_accept_with_space_and_with_the_configured_key() {
        if !in_direct_mode("menus_and_shops_accept_with_space_and_with_the_configured_key", "input_game_menu_accept = K\n") { return; }
        let (foot, vehicle) = (name_hash("OnFoot"), name_hash("InVehicle"));
        let mut frames = Frames::new();
        let pressed = |frames: &mut Frames, contexts: &[u32], keys: &[u8]| {
            frames.tick(contexts, b"");
            let written = frames.tick(contexts, keys);
            [396, 425, 398, 426].map(|index| written.get(&index).copied().unwrap_or(0.0) > 0.0)
        };
        for place in [foot, vehicle] {
            let menu = [place, PAUSED];
            assert_eq!(pressed(&mut frames, &menu, &[SPACE]), [true, true, false, false], "{place:#x}");
            assert_eq!(pressed(&mut frames, &menu, &[ENTER]), [true, false, false, false], "{place:#x}");
            assert_eq!(pressed(&mut frames, &menu, b"K"), [false, true, false, false], "{place:#x}");
            assert_eq!(pressed(&mut frames, &menu, b"R")[2..], [true, false], "{place:#x}");
            assert_eq!(pressed(&mut frames, &[place, SHOP], &[SPACE])[1], true, "{place:#x}");
            assert_eq!(pressed(&mut frames, &[place, SHOP], b"K")[1], true, "{place:#x}");
            assert_eq!(pressed(&mut frames, &[place, SHOP], b"R")[3], true, "{place:#x}");
            assert_eq!(pressed(&mut frames, &[place, SHOP], b"F")[1], false, "{place:#x}");
        }
    }

    #[test]
    fn the_camera_key_changes_the_camera_on_foot_and_in_a_vehicle() {
        if !in_direct_mode("the_camera_key_changes_the_camera_on_foot_and_in_a_vehicle", "") { return; }
        let mut frames = Frames::new();
        for place in ["OnFoot", "InVehicle"] {
            for (key, pressed) in [(b'V', [true, false]), (0x27, [false, true])] {
                let written = frames.tick(&[name_hash(place)], &[key]);
                assert_eq!([1, 42].map(|index| written.get(&index).is_some_and(|value| *value > 0.0)), pressed, "{place} {key:#x}");
            }
        }
    }

    #[test]
    fn frame_buffers_are_reused_across_key_and_action_changes() {
        let host = Mutex::new(HostInput::default());
        let mut scratch = FrameScratch::default();
        let keys_ptr = scratch.keys.as_ptr();
        let filtered_ptr = scratch.filtered.as_ptr();
        let writes_ptr = scratch.writes.as_ptr();
        let current_ptr = scratch.current.0.as_ptr();
        let previous_ptr = scratch.previous.0.as_ptr();
        for frame in 0..128 {
            let key = KeyState { virtual_key: b'A' + (frame % 20) as u8, ..KeyState::default() };
            host.lock().unwrap().publish_at(&[key], true, Instant::now());
            assert_eq!(sample(&host, &mut scratch.keys, &mut scratch.presses), Some(true));
            scratch.filtered.clear();
            scratch.filtered.extend_from_slice(&scratch.keys);
            scratch.current.0.clear();
            scratch.current.insert(frame % 5, 1.0);
            scratch.current.insert(frame % 5, 0.5);
            transitions(&mut scratch.previous, &mut scratch.current, &mut scratch.writes);
            assert_eq!(scratch.writes[0], (frame % 5, 0.5));
            assert_eq!(scratch.keys.as_ptr(), keys_ptr);
            assert_eq!(scratch.filtered.as_ptr(), filtered_ptr);
            assert_eq!(scratch.writes.as_ptr(), writes_ptr);
            assert!(scratch.current.0.as_ptr() == current_ptr || scratch.current.0.as_ptr() == previous_ptr);
            assert!(scratch.previous.0.as_ptr() == current_ptr || scratch.previous.0.as_ptr() == previous_ptr);
        }
    }

    #[test]
    fn action_values_match_the_previous_order_and_release_semantics() {
        let mut previous = ActionValues::default();
        let mut current = ActionValues::default();
        let mut writes = Vec::new();
        let mut expected_previous = BTreeMap::new();
        let mut state = 0x47a3_2b19u32;
        for _ in 0..500 {
            let mut expected = BTreeMap::new();
            current.0.clear();
            for _ in 0..32 {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                if state & 1 == 0 { continue; }
                let hash = (state >> 8) % 40;
                let value = ((state >> 16) % 3 + 1) as f32;
                current.insert(hash, value);
                expected.insert(hash, value);
            }
            let mut expected_writes: Vec<_> = expected.iter().map(|(&hash, &value)| (hash, value)).collect();
            expected_writes.extend(expected_previous.keys().filter(|hash| !expected.contains_key(hash)).map(|&hash| (hash, 0.0)));
            transitions(&mut previous, &mut current, &mut writes);
            assert_eq!(writes, expected_writes);
            expected_previous = expected;
        }
    }
}
