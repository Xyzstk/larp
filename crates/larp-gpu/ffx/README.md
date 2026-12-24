# FidelityFX frame-interpolation sources

The sources `build.rs` compiles into the passes `src/fgcar/swap.rs` puts in
place of AMD's: thirteen files of the
[FidelityFX SDK](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK)
v2.4.0 (`7539ae8b`), in its layout, with `patches/fsr3-*.patch` applied.
MIT-licensed by AMD (`LICENSE.txt`); each file carries the notice.

Not edited by hand: change a patch, then run
`tools/vendor-ffx-fg-sources.ps1 -Sdk <FidelityFX-SDK v2.4.0 checkout>`.

Tested with dxc 1.8.2502.11 (Windows SDK 10.0.26100.0), whose builds are
byte for byte the DXIL once committed here; another dxc may emit other
bytes.
