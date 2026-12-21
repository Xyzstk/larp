#!/usr/bin/env bash
# The temporary Wine launch command is cleaned up even if writing it fails.
set -euo pipefail

linux_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
pkg="$work/package"
mkdir -p "$pkg/linux" "$pkg/bin" "$work/proton" "$work/helpers"
cp "$linux_dir/"{common,run}.sh "$pkg/linux"
printf 'binary fixture\n' > "$pkg/bin/larp.exe"
touch "$work/game.exe" "$work/proton/proton"
cat > "$work/helpers/cat" <<'STUB'
#!/usr/bin/env bash
if [[ "${FAIL_WRITE:-0}" == 1 && "$#" == 0 ]]; then
  printf 'injected batch write failure\n' >&2
  exit 73
fi
exec "$REAL_CAT" "$@"
STUB
cat > "$work/helpers/umu-run" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$@" > "$TRACE"
STUB
chmod +x "$work/helpers/"{cat,umu-run}

REAL_CAT="$(command -v cat)"
export REAL_CAT TRACE="$work/umu"
export PATH="$work/helpers:$PATH" PROTONPATH="$work/proton"
export LARP_LINUX_DATA="$work/data" LARP_LINUX_CACHE="$work/cache"
export LARP_LINUX_LOG="$work/play.log" LARP_LINUX_CONFIG=/dev/null
export WINEPREFIX="$work/prefix"

assert_no_batch() {
  if compgen -G "$LARP_LINUX_CACHE/larp-launch.*.cmd" >/dev/null; then
    printf 'temporary launch batch remains in %s\n' "$LARP_LINUX_CACHE" >&2
    exit 1
  fi
}
bash "$pkg/linux/run.sh" --dry-run --no-tail --gpu nvidia "$work/game.exe"
test -s "$TRACE"
assert_no_batch
rm "$TRACE"

status=0
FAIL_WRITE=1 bash "$pkg/linux/run.sh" --dry-run --no-tail --gpu nvidia "$work/game.exe" \
  > "$work/failure.log" 2>&1 || status=$?
test "$status" -eq 73
grep -Fq 'injected batch write failure' "$work/failure.log"
test ! -e "$TRACE"
assert_no_batch
printf 'PASS: temporary batch cleaned up on success and write failure\n'
