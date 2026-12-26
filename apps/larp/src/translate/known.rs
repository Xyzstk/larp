//! The large files of the game that hold no shaders. All its shaders are in
//! the executable, the shader archive and two of its libraries. The rest are
//! textures, models, sound and the like, and reading those through for shader
//! markers took nearly all the time of a preparation.
//!
//! A file is left out only when its kind and its size to the byte are those of
//! a file of build 1.0.2.1 in these tables. A file of another build, one that
//! a mod changed and one that was added are read as any other.

use std::path::Path;

/// Sizes in bytes of the build's archives without shaders. Files under 16 MiB
/// are in neither table: they cost nothing to read.
const ARCHIVES: &[u64] = &[
    61_987_040, 78_023_728, 192_585_024, 198_354_992, 481_544_304, 810_581_008, 1_295_760_752,
    4_407_626_384, 4_798_213_264, 6_707_512_496, 8_297_921_520, 8_832_481_776, 20_022_508_672,
    28_543_454_672, 76_155_065_056,
];

/// The same of its texture files.
const TEXTURES: &[u64] = &[
    21_081_856, 24_529_408, 34_411_776, 35_286_784, 135_676_160, 151_531_776, 193_522_176,
    195_418_624, 222_333_440, 238_897_664, 491_507_456, 494_316_032, 497_391_360, 510_001_152,
    697_378_560, 739_758_848, 838_474_496, 845_115_648, 881_431_552, 883_202_048, 890_206_208,
    898_113_536, 900_875_008, 937_699_072, 953_116_416, 957_291_520, 965_556_736, 983_620_352,
    1_239_990_784, 1_256_908_800, 1_304_458_240, 1_328_911_616, 1_421_518_080, 1_745_923_072,
    1_746_187_776, 1_755_748_608, 1_765_679_616, 1_787_349_760, 1_791_670_784, 1_818_806_528,
    1_840_029_440, 1_890_978_048, 1_946_070_528, 2_674_379_008, 2_688_808_960, 2_718_679_808,
    2_739_444_480, 2_741_339_648, 2_775_084_288, 2_780_145_920, 2_828_296_704,
];

/// Whether the file at `path`, of `size` bytes, is one that is known to hold
/// no shader.
pub(super) fn holds_no_shader(path: &Path, size: u64) -> bool {
    let kind = |kind: &str| path.extension().is_some_and(|e| e.eq_ignore_ascii_case(kind));
    kind("rpf") && ARCHIVES.contains(&size) || kind("ttpf") && TEXTURES.contains(&size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_known_by_its_kind_and_its_whole_size() {
        let known = |path: &str, size| holds_no_shader(Path::new(path), size);
        for (path, size) in [("game/levels.rpf", 76_155_065_056), ("LEVELS.RPF", 76_155_065_056), ("data/ui.ttpf", 845_115_648)] {
            assert!(known(path, size), "{path}");
            // Another build's or a changed one, even by one byte.
            assert!(!known(path, size + 1), "{path}");
            assert!(!known(path, size - 1), "{path}");
        }
        assert!(!known("levels.rpf", 845_115_648), "the size of a file of the other kind");
        for other in ["game_scarlett_master.exe", "some.dll", "levels", "levels.rpf.bak"] {
            assert!(!known(other, 76_155_065_056), "{other}");
        }
    }

    /// The shader archive's own size stands here only: it must not get into
    /// the tables, nor may a file too small to matter.
    #[test]
    fn the_shader_archive_and_small_files_are_not_in_the_tables() {
        assert!(!holds_no_shader(Path::new("shaders.rpf"), 411_695_600));
        for size in ARCHIVES.iter().chain(TEXTURES) {
            assert!(*size >= 16 << 20, "{size}");
        }
    }
}
