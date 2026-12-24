# Writes crates/larp-gpu/ffx/ (the sources crates/larp-gpu/build.rs compiles into the
# frame-interpolation passes) from FidelityFX SDK v2.4.0 with patches/fsr3-*.patch.
# usage: tools/vendor-ffx-fg-sources.ps1 -Sdk <FidelityFX-SDK v2.4.0 checkout>
# Run it after changing a patch; the folder is not edited by hand.
param(
    [Parameter(Mandatory)] [string] $Sdk
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$out = Join-Path $root 'crates\larp-gpu\ffx'
# Every file the four builds read (dxc -P lists them), in the SDK's layout:
# ffx_frameinterpolation_callbacks_hlsl.h reaches ffx_core.h by a relative path.
$files = @(
    'Kits\FidelityFX\api\internal\gpu\ffx_common_types.h',
    'Kits\FidelityFX\api\internal\gpu\ffx_core.h',
    'Kits\FidelityFX\api\internal\gpu\ffx_core_gpu_common.h',
    'Kits\FidelityFX\api\internal\gpu\ffx_core_gpu_common_half.h',
    'Kits\FidelityFX\api\internal\gpu\ffx_core_hlsl.h',
    'Kits\FidelityFX\api\internal\gpu\ffx_core_portability.h',
    'Kits\FidelityFX\framegeneration\fsr3\include\gpu\frameinterpolation\ffx_frameinterpolation.h',
    'Kits\FidelityFX\framegeneration\fsr3\include\gpu\frameinterpolation\ffx_frameinterpolation_callbacks_hlsl.h',
    'Kits\FidelityFX\framegeneration\fsr3\include\gpu\frameinterpolation\ffx_frameinterpolation_common.h',
    'Kits\FidelityFX\framegeneration\fsr3\include\gpu\frameinterpolation\ffx_frameinterpolation_disocclusion_mask.h',
    'Kits\FidelityFX\framegeneration\fsr3\include\gpu\frameinterpolation\ffx_frameinterpolation_resources.h',
    'Kits\FidelityFX\framegeneration\fsr3\internal\shaders\ffx_frameinterpolation_disocclusion_mask_pass.hlsl',
    'Kits\FidelityFX\framegeneration\fsr3\internal\shaders\ffx_frameinterpolation_pass.hlsl'
)
# Outside the repository: inside one, git apply takes paths from its top.
$work = Join-Path ([IO.Path]::GetTempPath()) ("larp-ffx-fg-" + [guid]::NewGuid())
try {
    foreach ($f in $files) {
        $to = Join-Path $work $f
        New-Item -ItemType Directory -Force (Split-Path -Parent $to) | Out-Null
        Copy-Item (Join-Path $Sdk $f) $to
    }
    # In this order; each pass is built with all of them.
    foreach ($p in 'fsr3-car-disocclusion', 'fsr3-edge-fade', 'fsr3-car-shadow') {
        git -C $work apply --whitespace=nowarn (Join-Path $root "patches\$p.patch")
        if ($LASTEXITCODE -ne 0) { throw "$p.patch did not apply: is the SDK v2.4.0?" }
    }
    Remove-Item -Recurse -Force (Join-Path $out 'Kits') -ErrorAction SilentlyContinue
    foreach ($f in $files) {
        $to = Join-Path $out $f
        New-Item -ItemType Directory -Force (Split-Path -Parent $to) | Out-Null
        Copy-Item (Join-Path $work $f) $to
    }
    Write-Host "wrote $($files.Count) files under $out"
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
