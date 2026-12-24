#!/usr/bin/env bash
# linux/run.sh gives Mesa a shader cache of the game's own with room for its
# pipelines, on cards Mesa drives, and leaves a folder the user named alone.
# Run: linux/tests/mesa-shader-cache.sh   (exit status 0 when every case passes)
set -euo pipefail

linux_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

mkdir -p "$tmp/package/linux" "$tmp/package/bin" "$tmp/proton" "$tmp/drm"
cp "$linux_dir/run.sh" "$linux_dir/common.sh" "$tmp/package/linux/"
printf 'binary fixture\n' > "$tmp/package/bin/larp.exe"
touch "$tmp/game.exe" "$tmp/proton/proton"

failed=0
# expect <name> <gpu> <folder> <limit> [VAR=value ...]
expect() {
  local name="$1" gpu="$2" folder="$3" limit="$4" out got_folder got_limit
  shift 4
  out="$(env -i PATH="$PATH" HOME="$tmp" LARP_LINUX_CONFIG=/dev/null LARP_NO_NIX_AUTO=1 \
    PROTONPATH="$tmp/proton" LARP_LINUX_CACHE="$tmp/cache" LARP_DRM_SYSFS="$tmp/drm" LARP_LINUX_GPU="$gpu" "$@" \
    bash "$tmp/package/linux/run.sh" --print-env "$tmp/game.exe" 2>/dev/null)"
  got_folder="$(sed -n 's/^MESA_SHADER_CACHE_DIR: *//p' <<<"$out")"
  got_limit="$(sed -n 's/^MESA_SHADER_CACHE_MAX_SIZE: *//p' <<<"$out")"
  if [[ "$got_folder" != "$folder" || "$got_limit" != "$limit" ]]; then
    printf 'FAIL: %s: %q with limit %q, not %q with %q\n' "$name" "$got_folder" "$got_limit" "$folder" "$limit" >&2
    failed=1
  fi
}

own="$tmp/cache/mesa-shader-cache"
expect 'AMD' amd "$own" 16G
expect 'another card (Intel)' auto "$own" 16G
expect 'a limit of the user' amd "$own" 4G MESA_SHADER_CACHE_MAX_SIZE=4G
expect 'a folder of the user' amd /elsewhere '(unset)' MESA_SHADER_CACHE_DIR=/elsewhere
expect 'NVIDIA' nvidia '(unset)' '(unset)'
[[ ! -e "$own" ]] || { echo 'FAIL: --print-env made the folder' >&2; failed=1; }

# Exercise the non-print launch path with a fake umu-run. This verifies that
# the default cache directory exists before Proton starts and that the
# configured path and limit reach the launched process.
mkdir -p "$tmp/bin"
cat > "$tmp/bin/umu-run" <<'EOF'
#!/usr/bin/env bash
printf 'DIR=%s\nSIZE=%s\n' "$MESA_SHADER_CACHE_DIR" "${MESA_SHADER_CACHE_MAX_SIZE-}" > "$LARP_TEST_ENV"

if [[ -d "$MESA_SHADER_CACHE_DIR" ]]; then
  printf 'READY=yes\n' >> "$LARP_TEST_ENV"
else
  printf 'READY=no\n' >> "$LARP_TEST_ENV"
fi
printf 'MOUNTS=%s\n' "${PRESSURE_VESSEL_FILESYSTEMS_RW:-}" >> "$LARP_TEST_ENV"
exit 0
EOF
chmod +x "$tmp/bin/umu-run" "$tmp/proton/proton"

launch_cache="$tmp/launch-cache"
launch_env_file="$tmp/launch.env"
launch_log="$tmp/launch.log"
launch_env=(
  "PATH=$tmp/bin:$PATH"
  "HOME=$tmp"
  "LARP_LINUX_CONFIG=/dev/null"
  "LARP_NO_NIX_AUTO=1"
  "PROTONPATH=$tmp/proton"
  "LARP_LINUX_CACHE=$launch_cache"
  "LARP_DRM_SYSFS=$tmp/drm"
  "LARP_LINUX_GPU=amd"
  "LARP_TEST_ENV=$launch_env_file"
)
if ! env -i "${launch_env[@]}" bash "$tmp/package/linux/run.sh" --dry-run --no-tail "$tmp/game.exe" >"$launch_log" 2>&1; then
  echo 'FAIL: dry-run launch did not reach umu-run' >&2
  cat "$launch_log" >&2
  failed=1
fi
if [[ -f "$launch_env_file" ]]; then
  got_dir="$(sed -n 's/^DIR=//p' "$launch_env_file")"
  got_size="$(sed -n 's/^SIZE=//p' "$launch_env_file")"
  got_ready="$(sed -n 's/^READY=//p' "$launch_env_file")"
  if [[ "$got_dir" != "$launch_cache/mesa-shader-cache" || "$got_size" != 16G || "$got_ready" != yes ]]; then
    echo "FAIL: launch used $got_dir / $got_size / cache-ready=$got_ready" >&2
    failed=1
  fi
else
  echo 'FAIL: umu-run did not capture the Mesa cache environment' >&2
  failed=1
fi
[[ -d "$launch_cache/mesa-shader-cache" ]] || { echo 'FAIL: normal launch did not create its Mesa cache directory' >&2; failed=1; }

# A folder of the user is made before the start, and one outside every other
# mount has to be writable in the container too, or Mesa finds nothing there and
# keeps nothing. Two folders: the test can make the first, but only root can make
# one in /mnt, and the mounts leave out all of /tmp.
for folder in "$tmp/user-cache" "/mnt/larp-mesa-cache-test-$$"; do
  rm -f "$launch_env_file"
  if ! env -i "${launch_env[@]}" "MESA_SHADER_CACHE_DIR=$folder" \
    bash "$tmp/package/linux/run.sh" --dry-run --no-tail "$tmp/game.exe" >"$launch_log" 2>&1; then
    echo "FAIL: launch with the user's folder $folder did not reach umu-run" >&2
    cat "$launch_log" >&2
    failed=1
  fi
  got_dir="$(sed -n 's/^DIR=//p' "$launch_env_file" 2>/dev/null || true)"
  got_ready="$(sed -n 's/^READY=//p' "$launch_env_file" 2>/dev/null || true)"
  got_mounts="$(sed -n 's/^MOUNTS=//p' "$launch_env_file" 2>/dev/null || true)"
  if [[ "$got_dir" != "$folder" ]]; then
    echo "FAIL: the launch used $got_dir, not the user's folder $folder" >&2
    failed=1
  fi
  if [[ "$folder" == /mnt/* ]]; then
    rmdir "$folder" 2>/dev/null || true
    if [[ ":$got_mounts:" != *":$folder:"* ]]; then
      echo "FAIL: the user's folder $folder is not in the mounts: $got_mounts" >&2
      failed=1
    fi
  elif [[ "$got_ready" != yes ]]; then
    echo "FAIL: the user's folder $folder was not made before the start" >&2
    failed=1
  fi
done

[[ "$failed" -eq 0 ]] || exit 1
printf 'Mesa shader cache checks passed.\n'
