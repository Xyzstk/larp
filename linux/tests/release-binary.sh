#!/usr/bin/env bash
# The launcher makes its file choice before handing control to Proton.
set -euo pipefail

linux_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
package="$work/test package"
build="$package/target/x86_64-pc-windows-msvc/release/larp.exe"
release="$package/bin/larp.exe"
mkdir -p "$package/linux" "$package/bin" "$(dirname "$build")" "$work/proton" "$work/helpers"
cp "$linux_dir/"{common,run}.sh "$package/linux/"
touch "$work/proton/proton"
cat > "$work/helpers/umu-run" <<'STUB'
#!/usr/bin/env bash
printf '%s\n' "$1" > "$TRACE"
STUB
chmod +x "$work/helpers/umu-run"

export TRACE="$work/invocation" PROTONPATH="$work/proton"
export PATH="$work/helpers:$PATH"
export LARP_LINUX_DATA="$work/data" LARP_LINUX_CACHE="$work/cache"
export LARP_LINUX_LOG="$work/not-present.log" LARP_LINUX_CONFIG=/dev/null
export WINEPREFIX="$work/prefix"

printf 'packaged binary fixture\n' > "$release"
printf 'built binary fixture\n' > "$build"
bash "$package/linux/run.sh" --zip-logs
[[ "$(cat "$TRACE")" == "$build" ]]

: > "$build"
bash "$package/linux/run.sh" --zip-logs
[[ "$(cat "$TRACE")" == "$release" ]]

rm "$TRACE"
: > "$release"
if bash "$package/linux/run.sh" --zip-logs > "$work/output" 2>&1; then
  printf 'both incomplete files were accepted\n' >&2
  exit 1
fi
grep -Fq 'larp.exe is empty' "$work/output"
[[ ! -e "$TRACE" ]]
echo 'PASS: nonempty local/package fallback and empty-file error'
