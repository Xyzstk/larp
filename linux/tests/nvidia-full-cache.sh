#!/usr/bin/env bash
# linux/run.sh removes an NVIDIA shader cache whose data file has reached the
# 4 GiB the driver can index, with its index, before larp starts. It leaves
# smaller caches and folders that are not larp's alone.
# Run: linux/tests/nvidia-full-cache.sh   (exit status 0 when every case passes)
set -euo pipefail

linux_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
pkg="$work/package"
mkdir -p "$pkg/linux" "$pkg/bin" "$work/proton" "$work/helpers"
cp "$linux_dir/"{common,run}.sh "$pkg/linux"
printf 'binary fixture\n' > "$pkg/bin/larp.exe"
touch "$work/game.exe" "$work/proton/proton"
# Records which cache files larp would find.
cat > "$work/helpers/umu-run" <<'STUB'
#!/usr/bin/env bash
find "$CACHES" -type f \( -name '*.toc' -o -name '*.bin' \) -printf '%P\n' | sort > "$TRACE"
STUB
chmod +x "$work/helpers/umu-run"

export CACHES="$work/caches" TRACE="$work/found"
export PATH="$work/helpers:$PATH" PROTONPATH="$work/proton"
export LARP_LINUX_DATA="$work/data" LARP_LINUX_CACHE="$CACHES/larp cache"
export LARP_LINUX_LOG="$work/play.log" LARP_LINUX_CONFIG=/dev/null
export LARP_LINUX_DLSS_DIR="$work/dlss" WINEPREFIX="$work/prefix"
unset __GL_SHADER_DISK_CACHE_PATH

driver="GLCache/driver/device"
own="$LARP_LINUX_CACHE/gl-shader-cache/$driver"
other="$CACHES/other/$driver"
mkdir -p "$own" "$other"
# pair <folder> <name> <bytes>: a cache of that size, without using the space.
pair() {
  printf 'index\n' > "$1/$2.toc"
  truncate -s "$3" "$1/$2.bin"
}
limit=$((4 * 1024 * 1024 * 1024))
pair "$own" full "$limit"
pair "$own" grown "$((limit * 3))"
pair "$own" below "$((limit - 1024))"
pair "$own" edge "$((limit - 1))"
pair "$other" full "$limit"

launch() {
  local gpu="$1"
  shift
  bash "$pkg/linux/run.sh" "$@" --gpu "$gpu" "$work/game.exe" > "$work/out" 2>&1
}
assert_found() {
  if ! diff -u <(printf '%s\n' "$@" | sort) "$TRACE" >&2; then
    printf 'unexpected cache files (- expected, + found); run.sh said:\n' >&2
    cat "$work/out" >&2
    exit 1
  fi
}

full=("larp cache/gl-shader-cache/$driver/full."{toc,bin})
grown=("larp cache/gl-shader-cache/$driver/grown."{toc,bin})
below=("larp cache/gl-shader-cache/$driver/below."{toc,bin})
edge=("larp cache/gl-shader-cache/$driver/edge."{toc,bin})
others=("other/$driver/full."{toc,bin})

# An AMD launch must not evict an NVIDIA cache that will be used next time.
launch amd --dry-run --no-tail
assert_found "${full[@]}" "${grown[@]}" "${below[@]}" "${edge[@]}" "${others[@]}"

launch nvidia --print-env
test -e "$own/full.bin" || { printf -- '--print-env removed a cache\n' >&2; exit 1; }

launch nvidia --dry-run --no-tail
assert_found "${below[@]}" "${edge[@]}" "${others[@]}"
grep -Fq "$own/full.bin" "$work/out" || { printf 'the removal was not reported\n' >&2; exit 1; }

# A folder the player chose may hold other programs' shaders.
__GL_SHADER_DISK_CACHE_PATH="$CACHES/other" launch nvidia --dry-run --no-tail
assert_found "${below[@]}" "${edge[@]}" "${others[@]}"

printf 'PASS: a full NVIDIA shader cache is removed before larp starts\n'
