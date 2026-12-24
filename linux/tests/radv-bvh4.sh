#!/usr/bin/env bash
# linux/run.sh on RADV: RDNA 4 cards on Mesa 26.2 get RADV_DEBUG=bvh4 (#1761),
# nothing else does unless LARP_RADV_BVH4 says so; and what is said after a run
# that lost the card. Fake cards, manifests and libraries: no GPU needed.
# Run: linux/tests/radv-bvh4.sh   (exit status 0 when every case passes)
set -euo pipefail

linux_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/package/linux" "$tmp/package/bin" "$tmp/proton" "$tmp/icd" "$tmp/lib" "$tmp/drm/card0/device"
cp "$linux_dir/run.sh" "$linux_dir/common.sh" "$tmp/package/linux/"
printf 'binary fixture\n' > "$tmp/package/bin/larp.exe"
touch "$tmp/game.exe" "$tmp/proton/proton"
printf '{"ICD": {"api_version": "1.4.0",\n "library_path": "../lib/libvulkan_radeon.so"}}\n' > "$tmp/icd/radeon_icd.x86_64.json"
printf '{"ICD": {"library_path": "../lib/old32.so"}}\n' > "$tmp/icd/radeon_icd.i686.json"
printf '\0Mesa 25.0.0\0' > "$tmp/lib/old32.so"

card() { printf '%s\n' "$1" > "$tmp/drm/card0/device/vendor"; printf '%s\n' "$2" > "$tmp/drm/card0/device/device"; }
mesa() { printf '\1\0radv\0Mesa %s (git-0)\0\n' "$1" > "$tmp/lib/libvulkan_radeon.so"; }

failed=0
# expect <name> <expected RADV_DEBUG> [VAR=value ...]
expect() {
  local name="$1" expected="$2" out actual
  shift 2
  out="$(env -i PATH="$PATH" HOME="$tmp" LARP_LINUX_CONFIG=/dev/null LARP_NO_NIX_AUTO=1 \
    PROTONPATH="$tmp/proton" LARP_DRM_SYSFS="$tmp/drm" LARP_VULKAN_ICD_DIRS="$tmp/icd" "$@" \
    bash "$tmp/package/linux/run.sh" --print-env "$tmp/game.exe" 2>/dev/null)"
  actual="$(sed -n 's/^RADV_DEBUG: *//p' <<<"$out")"
  if [[ "$actual" != "$expected" ]]; then
    printf 'FAIL: %s: RADV_DEBUG is %q, not %q\n' "$name" "$actual" "$expected" >&2
    failed=1
  fi
}

card 0x1002 0x7550
mesa 26.2.5
expect 'RX 9070 XT, Mesa 26.2.5' bvh4
expect "the user's flags are kept" nohiz,bvh4 RADV_DEBUG=nohiz
expect 'already asked for' bvh4,nohiz RADV_DEBUG=bvh4,nohiz
expect 'switched off' '(unset)' LARP_RADV_BVH4=0
expect 'a manifest named by the user' bvh4 LARP_VULKAN_ICD_DIRS= VK_DRIVER_FILES="$tmp/icd/radeon_icd.x86_64.json"
expect 'no manifest: version unknown' '(unset)' LARP_VULKAN_ICD_DIRS=
expect 'another driver' '(unset)' AMD_VULKAN_ICD=AMDVLK
mesa 26.3.1
expect 'RX 9070 XT, Mesa 26.3.1' '(unset)'
expect 'asked for on Mesa 26.3.1' bvh4 LARP_RADV_BVH4=1
mesa 26.2.5
card 0x1002 0x7590
expect 'RX 9060 XT' bvh4
card 0x1002 0x744c
expect 'RX 7900 XTX' '(unset)'
card 0x10de 0x7550
expect "NVIDIA's own number" '(unset)'

# No guess from the launch directory or a host library when a bare soname
# might mean a different driver in the launch environment.
(
  cd "$tmp"
  name=libvulkan_radeon_bvh4_fixture.txt
  printf '{"ICD":{"library_path":"%s"}}\n' "$name" > "$tmp/icd/radeon_icd.x86_64.json"
  printf 'Mesa 26.2.5\n' > "$name"
  printf 'Mesa 26.3.1\n' > "$tmp/lib/$name"
  export VK_DRIVER_FILES="$tmp/icd/radeon_icd.x86_64.json"
  export LD_LIBRARY_PATH="$tmp/lib"
  # shellcheck source=/dev/null
  source "$linux_dir/common.sh"
  if larp_radv_mesa_version; then echo 'FAIL: guessed from a bare soname with a custom loader path' >&2; exit 1; fi
  unset LD_LIBRARY_PATH
  if larp_radv_mesa_version; then echo 'FAIL: looked up an unresolved soname in the launch directory' >&2; exit 1; fi
  printf '{"ICD":{"library_path":"../lib/%s"}}\n' "$name" > "$VK_DRIVER_FILES"
  export LD_LIBRARY_PATH="$tmp/lib"
  [[ "$(larp_radv_mesa_version)" == 26.3.1 ]]
)

# hint <VKD3D_CONFIG> <RADV_DEBUG> <MESA_VERSION>: what is said after the run in $tmp/play.log.
# shellcheck disable=SC2016 # $1, $2 and $3 are the inner shell's
hint() {
  local mesa="${3:-26.3.0}"; env -i PATH="$PATH" HOME="$tmp" LARP_DRM_SYSFS="$tmp/drm" VKD3D_CONFIG="$1" RADV_DEBUG="$2" \
    bash -c 'source "$1/common.sh"; larp_radv_device_lost_hint "$2" "$3"' _ "$tmp/package/linux" "$tmp/play.log" "$mesa" 2>&1
}
card 0x1002 0x7550
printf 'host GPU frame 1\n[larp exited with code 0]\n' > "$tmp/play.log"
[[ -z "$(hint '' '')" ]] || { echo 'FAIL: a hint after a run that lost nothing' >&2; failed=1; }
printf 'ERROR host GPU device removed after a submission of 3 lists\n' > "$tmp/play.log"
said="$(hint pipeline_library_app_cache '')"
for want in 'Mesa 26.3.0' 'update Mesa to 26.3.1 or newer' LARP_RADV_BVH4=1 'VKD3D_CONFIG=pipeline_library_app_cache,memory_allocator_skip_clear'; do
  grep -qF -- "$want" <<<"$said" || { printf 'FAIL: the hint lacks %s\n' "$want" >&2; failed=1; }
done
said="$(hint pipeline_library_app_cache '' 26.3.1)"
for want in 'Mesa 26.3.1' 'already includes the RDNA 4 BVH fixes' 'LARP_RADV_BVH4=1 as a diagnostic override'; do
  grep -qF -- "$want" <<<"$said" || { printf 'FAIL: current Mesa hint lacks %s\n' "$want" >&2; failed=1; }
done
if grep -qF 'update Mesa to 26.3.1 or newer' <<<"$said"; then
  echo 'FAIL: a current Mesa version was told to update to itself' >&2
  failed=1
fi

said="$(hint memory_allocator_skip_clear bvh4)"
if grep -qE 'BVH4|skip_clear' <<<"$said"; then
  echo 'FAIL: the hint names what is already set' >&2
  failed=1
fi

[[ "$failed" -eq 0 ]] || exit 1
printf 'RADV BVH4 checks passed.\n'
