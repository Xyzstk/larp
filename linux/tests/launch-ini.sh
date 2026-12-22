#!/usr/bin/env bash
# Tests larp_load_launch_ini (linux/common.sh), the reader run.sh takes the
# LARP_* switches from launch.ini with. Needs no title, no Proton and no
# network.
#
#   ./linux/tests/launch-ini.sh
#
# No `set -e`: a failed assertion must not stop the ones after it.
set -uo pipefail

TESTS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
COMMON_SH="$TESTS_DIR/../common.sh"

WORK="$(cd "$(mktemp -d)" && pwd -P)"
trap 'rm -rf "$WORK"' EXIT

# shellcheck source=/dev/null
source "$COMMON_SH"

# A launch below is decided by launch.ini and by what this suite names, not by a
# LARP_* value inherited from the shell that runs it: `LARP_HDR=0
# ./linux/tests/launch-ini.sh` would otherwise override what a file sets. The
# allowlist array itself is kept -- only the switches it names are cleared.
for name in "${LARP_LAUNCH_INI_KEYS[@]}"; do
  unset "$name"
done

FAILED=0

fail() {
  printf 'FAIL: %s\n' "$1" >&2
  FAILED=1
}

assert_eq() {
  local what="$1" expected="$2" actual="$3"
  if [[ "$expected" == "$actual" ]]; then
    printf 'ok: %s\n' "$what"
  else
    fail "$what"
    printf '  expected: %s\n  actual:   %s\n' "$expected" "$actual" >&2
  fi
}

# The value larp_load_launch_ini leaves in $key for the given files, with the
# caller's own value for that key out of the way so the file is what is read.
value_of() {
  local key="$1"
  shift
  (
    unset "$key"
    larp_load_launch_ini "$@" 2>/dev/null
    if [[ -n "${!key+x}" ]]; then
      printf '%s' "${!key}"
    else
      printf '<unset>'
    fi
  )
}

# The package's own launch.ini, as the launchers ship it: every switch is
# commented out, and the ones a user turns on keep the spacing and comments
# around them.
cat > "$WORK/launch.ini" <<'EOF'
; Linux launch settings for larp: read by linux/run.sh at each launch.

; The cheapest large win on a card short of GPU time.
; LARP_UPSCALER_SCALE = performance

; Streamed textures one or two levels coarser than the title asks for.
LARP_TEXTURE_DETAIL = 1 level down

; A switch that has a comment after it.
LARP_FRAME_RATE = 40 ; the menu's 40, not 60

; A switch that is on, and one left empty on purpose.
LARP_NO_TEARING = 1
LARP_DISPLAY_MODE =
EOF

assert_eq "a commented-out switch stays unset" "<unset>" \
  "$(value_of LARP_UPSCALER_SCALE "$WORK/launch.ini")"
assert_eq "spaces around the =" "1 level down" \
  "$(value_of LARP_TEXTURE_DETAIL "$WORK/launch.ini")"
assert_eq "a comment after the value" "40" \
  "$(value_of LARP_FRAME_RATE "$WORK/launch.ini")"
assert_eq "a switch that is on" "1" \
  "$(value_of LARP_NO_TEARING "$WORK/launch.ini")"
assert_eq "a switch left empty is empty, not unset" "" \
  "$(value_of LARP_DISPLAY_MODE "$WORK/launch.ini")"

# The last line without a newline is still read.
printf 'LARP_GUARD_HOT = 40' > "$WORK/last.ini"
assert_eq "last line without a newline" "40" \
  "$(value_of LARP_GUARD_HOT "$WORK/last.ini")"

# A file copied from a Windows install keeps its CRLF line ends.
printf 'LARP_FRAME_RATE = 60\r\nLARP_TEXTURE_DETAIL = 2 levels down\r\n' > "$WORK/crlf.ini"
assert_eq "CRLF: first key" "60" \
  "$(value_of LARP_FRAME_RATE "$WORK/crlf.ini")"
assert_eq "CRLF: second key" "2 levels down" \
  "$(value_of LARP_TEXTURE_DETAIL "$WORK/crlf.ini")"

# A key named twice in one file: the later line wins, as in the other ini
# files here.
printf 'LARP_UPSCALER = dlss\nLARP_UPSCALER = fsr\n' > "$WORK/twice.ini"
assert_eq "a key named twice: the last wins" "fsr" \
  "$(value_of LARP_UPSCALER "$WORK/twice.ini")"

# The files are read in the order given: the user's copy wins over the
# package's.
printf 'LARP_UPSCALER = fsr\n' > "$WORK/user.ini"
printf 'LARP_UPSCALER = dlss\n' > "$WORK/package.ini"
assert_eq "the earlier file wins" "fsr" \
  "$(value_of LARP_UPSCALER "$WORK/user.ini" "$WORK/package.ini")"

# A value from the environment (or linux.env) wins over the file: the file's
# line is not read at all. The two sides must hold different values -- with the
# same value on both, a reader that took the file's anyway would pass for the
# wrong reason. An explicitly empty value is a choice too, and counts as set.
cat > "$WORK/env.ini" <<'EOF'
LARP_UPSCALER = dlss
LARP_NO_TEARING = 1
LARP_CVV = 1
EOF
assert_eq "an environment value wins over the file's" "off" \
  "$(
    LARP_UPSCALER=off
    export LARP_UPSCALER
    larp_load_launch_ini "$WORK/env.ini" 2>/dev/null
    printf '%s' "$LARP_UPSCALER"
  )"
assert_eq "0 in the environment wins over 1 in the file" "0" \
  "$(
    LARP_NO_TEARING=0
    export LARP_NO_TEARING
    larp_load_launch_ini "$WORK/env.ini" 2>/dev/null
    printf '%s' "$LARP_NO_TEARING"
  )"
assert_eq "an empty environment value wins over the file's" "" \
  "$(
    LARP_CVV=
    export LARP_CVV
    larp_load_launch_ini "$WORK/env.ini" 2>/dev/null
    printf '%s' "$LARP_CVV"
  )"

# A file copied from a Windows install can start with a UTF-8 BOM. It is not
# whitespace, so line 1 is read with it taken off: a comment there must not
# warn, and a switch there must still be read.
printf '\xef\xbb\xbf; a comment on line 1\nLARP_GUARD_HOT = 40\n' > "$WORK/bom-comment.ini"
warnings="$(larp_load_launch_ini "$WORK/bom-comment.ini" 2>&1 >/dev/null)"
assert_eq "a BOM-prefixed comment warns nothing" "" "$warnings"
assert_eq "a switch after a BOM is read" "40" \
  "$(value_of LARP_GUARD_HOT "$WORK/bom-comment.ini")"
printf '\xef\xbb\xbfLARP_GUARD_HOT = 40\n' > "$WORK/bom-key.ini"
assert_eq "a BOM-prefixed switch is read" "40" \
  "$(value_of LARP_GUARD_HOT "$WORK/bom-key.ini")"
printf '\xef\xbb\xbf\xef\xbb\xbfLARP_GUARD_HOT = 41\n\xef\xbb\xbfLARP_GUARD_HOT = 99\n' > "$WORK/bom-twice.ini"
assert_eq "repeated leading BOM: the first key is read, later marker is not removed" "41" \
  "$(value_of LARP_GUARD_HOT "$WORK/bom-twice.ini" 2>/dev/null)"

# A value with spaces in it is quoted, as docs/linux.md tells users to do. larp
# reads a value as written, so the quotes are taken off here; a quote that is
# not a matching pair stays, because that is what the user typed.
cat > "$WORK/quoted.ini" <<'EOF'
LARP_TEXTURE_DETAIL = "1 level down"
LARP_UPSCALER_SCALE = 'ultra performance'
LARP_CVV = "1"
LARP_DISPLAY_MODE = "borderless
EOF
cat > "$WORK/quoted-comment.ini" <<'EOF'
LARP_TEXTURE_DETAIL = "2 levels down" ; coarser still
EOF
assert_eq "double quotes around a value are taken off" "1 level down" \
  "$(value_of LARP_TEXTURE_DETAIL "$WORK/quoted.ini")"
assert_eq "single quotes around a value are taken off" "ultra performance" \
  "$(value_of LARP_UPSCALER_SCALE "$WORK/quoted.ini")"
assert_eq "quotes around a single word are taken off" "1" \
  "$(value_of LARP_CVV "$WORK/quoted.ini")"
assert_eq "a quoted value with a comment after it" "2 levels down" \
  "$(value_of LARP_TEXTURE_DETAIL "$WORK/quoted-comment.ini")"
assert_eq "an unbalanced quote stays as written" '"borderless' \
  "$(value_of LARP_DISPLAY_MODE "$WORK/quoted.ini")"

# A file that is not there is not an error.
assert_eq "a missing file is skipped" "<unset>" \
  "$(value_of LARP_UPSCALER "$WORK/not-there.ini")"

# A key that is not a LARP_* switch, and a line without an `=`, are named in a
# warning and skipped rather than exported.
cat > "$WORK/typo.ini" <<'EOF'
frame_rate = 60
LARP_FRAME_RATE 60
LARP_TEXTURE_DETAIL = 1 level down
EOF
warnings="$(larp_load_launch_ini "$WORK/typo.ini" 2>&1 >/dev/null)"
assert_eq "a non-LARP key is skipped" "<unset>" \
  "$(value_of frame_rate "$WORK/typo.ini")"
assert_eq "the good line after a typo is still read" "1 level down" \
  "$(value_of LARP_TEXTURE_DETAIL "$WORK/typo.ini")"
case "$warnings" in
  *'is not a LARP_* switch'*) printf 'ok: a non-LARP key warns\n' ;;
  *) fail "a non-LARP key warns"; printf '  stderr: %s\n' "$warnings" >&2 ;;
esac
# shellcheck disable=SC2016  # the backticks are the message's, not a substitution.
case "$warnings" in
  *'expected `key = value`'*) printf 'ok: a line without = warns\n' ;;
  *) fail "a line without = warns"; printf '  stderr: %s\n' "$warnings" >&2 ;;
esac

# A key that is a LARP_* switch but not one launch.ini sets -- a loader or path
# variable -- is refused: it says what larp opens rather than how it behaves, so
# it belongs in linux.env, the file a user writes themselves.
cat > "$WORK/loader.ini" <<'EOF'
LARP_SDL_PATH = /tmp/not-yours
LARP_DLSS_PATH = /tmp/not-yours
LARP_GAME_EXE = /tmp/not-yours.exe
LARP_TEXTURE_DETAIL = 1 level down
EOF
warnings="$(larp_load_launch_ini "$WORK/loader.ini" 2>&1 >/dev/null)"
assert_eq "a library path is not set from launch.ini" "<unset>" \
  "$(value_of LARP_SDL_PATH "$WORK/loader.ini")"
assert_eq "the DLSS model folder is not set from launch.ini" "<unset>" \
  "$(value_of LARP_DLSS_PATH "$WORK/loader.ini")"
assert_eq "the game path is not set from launch.ini" "<unset>" \
  "$(value_of LARP_GAME_EXE "$WORK/loader.ini")"
assert_eq "a switch after a refused key is still read" "1 level down" \
  "$(value_of LARP_TEXTURE_DETAIL "$WORK/loader.ini")"
case "$warnings" in
  *'not a switch launch.ini sets'*'linux.env'*) printf 'ok: a path variable warns and names linux.env\n' ;;
  *) fail "a path variable warns and names linux.env"; printf '  stderr: %s\n' "$warnings" >&2 ;;
esac

# The allowlist in common.sh and the shipped launch.ini must name the same
# switches, so a switch explained in the file is never silently refused.
file_keys="$(grep -oE '^;? ?LARP_[A-Z0-9_]+ *= *[^;]*$' "$TESTS_DIR/../launch.ini" \
  | sed -E 's/^;? ?//; s/ *=.*$//' | sort -u)"
allow_keys="$(printf '%s\n' "${LARP_LAUNCH_INI_KEYS[@]}" | sort -u)"
assert_eq "launch.ini names exactly the switches the allowlist sets" "$allow_keys" "$file_keys"

# The package's launch.ini must stay a file of commented-out defaults: an
# untouched copy changes nothing, for every switch the allowlist can set.
package_ini="$TESTS_DIR/../launch.ini"
if [[ -f "$package_ini" ]]; then
  left=""
  for key in "${LARP_LAUNCH_INI_KEYS[@]}"; do
    got="$(value_of "$key" "$package_ini")"
    if [[ "$got" != "<unset>" ]]; then
      left+="$key=$got "
    fi
  done
  assert_eq "the shipped launch.ini sets nothing by itself" "" "$left"
else
  fail "the shipped linux/launch.ini is there"
fi

# --print-env is how a user checks what launch.ini loaded, so it has to show
# every allowlisted switch: the ones a file set with their value, the ones
# nothing set marked as `(unset)`, and none of them twice. A throwaway package
# is enough here, because --print-env exits before anything is launched.
PKG="$WORK/package"
mkdir -p "$PKG/linux" "$PKG/bin" "$PKG/proton"
cp "$TESTS_DIR/../run.sh" "$PKG/linux/run.sh"
cp "$COMMON_SH" "$PKG/linux/common.sh"
cp "$TESTS_DIR/../launch.ini" "$PKG/linux/launch.ini"
printf 'binary fixture\n' > "$PKG/bin/larp.exe"
touch "$PKG/proton/proton" "$PKG/game.exe"
: > "$PKG/linux.env"
printf 'LARP_HDR = 1\nLARP_D3D12_DRED = 1\nLARP_TEXTURE_DETAIL = low\n' > "$PKG/launch.ini"

# run.sh --print-env on the throwaway package, with the caller's own tuning file
# out of the way. LARP_PRELOAD_THREADS is set here so the printed value is the
# one the caller chose; the unset case has its own check below.
print_env() {
  (
    cd "$PKG" || exit 1
    LARP_LINUX_CONFIG="$PKG/linux.env" \
    LARP_LINUX_DATA="$WORK/data" LARP_LINUX_CACHE="$WORK/cache" \
    WINEPREFIX="$WORK/pfx" PROTONPATH="$PKG/proton" \
    LARP_GAME_EXE="$PKG/game.exe" LARP_PRELOAD_THREADS=1 \
    "$@" bash linux/run.sh --print-env 2>&1
  )
}

# The same, with LARP_PRELOAD_THREADS unset: the launcher exports it only when
# the user chose a value, so a bare expansion here would make the diagnostic
# stop with "unbound variable" under `set -u` for anyone who never set it. An
# unset switch prints `(unset)`, the marker launch.ini's switches use, while an
# explicitly empty one prints empty: the two are not the same thing.
print_env_unset_preload_threads() {
  (
    cd "$PKG" || exit 1
    LARP_LINUX_CONFIG="$PKG/linux.env" \
    LARP_LINUX_DATA="$WORK/data" LARP_LINUX_CACHE="$WORK/cache" \
    WINEPREFIX="$WORK/pfx" PROTONPATH="$PKG/proton" \
    LARP_GAME_EXE="$PKG/game.exe" \
    env -u LARP_PRELOAD_THREADS bash linux/run.sh --print-env 2>&1
  )
}

# The same again, with LARP_PRELOAD_THREADS set to the empty string: the user
# chose "no value", which is not the same as never choosing one.
print_env_empty_preload_threads() {
  (
    cd "$PKG" || exit 1
    LARP_LINUX_CONFIG="$PKG/linux.env" \
    LARP_LINUX_DATA="$WORK/data" LARP_LINUX_CACHE="$WORK/cache" \
    WINEPREFIX="$WORK/pfx" PROTONPATH="$PKG/proton" \
    LARP_GAME_EXE="$PKG/game.exe" LARP_PRELOAD_THREADS='' \
    bash linux/run.sh --print-env 2>&1
  )
}

# The value --print-env reports for a switch.
printed_value() {
  printf '%s\n' "$2" | sed -n "s/^$1:[[:space:]]*\(.*\)$/\1/p"
}

rc=0
out="$(print_env)" || rc=$?
assert_eq "--print-env on a throwaway package" "0" "$rc"

# The diagnostic must work for a user who never set LARP_PRELOAD_THREADS,
# which is the default: the launcher only exports it when one was chosen.
rc=0
out_unset="$(print_env_unset_preload_threads)" || rc=$?
assert_eq "--print-env runs with LARP_PRELOAD_THREADS unset" "0" "$rc"
assert_eq "an unset LARP_PRELOAD_THREADS prints (unset), not an error" "(unset)" \
  "$(printed_value LARP_PRELOAD_THREADS "$out_unset")"

# An empty value is the user's choice of no value; it must not be reported as
# unset, or the diagnostic cannot tell the two apart.
out_empty="$(print_env_empty_preload_threads)"
assert_eq "an empty LARP_PRELOAD_THREADS prints empty, not (unset)" "" \
  "$(printed_value LARP_PRELOAD_THREADS "$out_empty")"

missing=""
twice=""
for key in "${LARP_LAUNCH_INI_KEYS[@]}"; do
  n="$(printf '%s\n' "$out" | grep -c "^$key:")"
  if [[ "$n" -eq 0 ]]; then
    missing+="$key "
  elif [[ "$n" -gt 1 ]]; then
    twice+="$key "
  fi
done
assert_eq "every allowlisted switch is printed" "" "$missing"
assert_eq "no switch is printed twice" "" "$twice"

assert_eq "a switch launch.ini set shows its value" "1" "$(printed_value LARP_HDR "$out")"
assert_eq "a switch the file set shows, not the default" "low" "$(printed_value LARP_TEXTURE_DETAIL "$out")"
assert_eq "a switch nothing set is marked" "(unset)" "$(printed_value LARP_UMA "$out")"

# A switch deliberately set to the empty string is not the same as an unset one,
# so it must not print as `(unset)`. `env` is the command that carries the
# assignment: `print_env LARP_UMA=` would try to run `LARP_UMA=` itself, exit
# 127, and a missing line would compare equal to an empty value -- a pass that
# proves nothing. So the status and the line are checked before the value.
rc=0
empty_out="$(print_env env LARP_UMA=)" || rc=$?
assert_eq "a switch set to the empty string still prints" "0" "$rc"
assert_eq "the empty switch's line is there" "1" "$(printf '%s\n' "$empty_out" | grep -c '^LARP_UMA:')"
assert_eq "an empty switch stays empty, not marked" "" "$(printed_value LARP_UMA "$empty_out")"

# The fixed table above the loop prints six switches launch.ini may set. Those
# lines carry the same marker: an unset one is `(unset)`, not a blank, so the
# diagnostic tells an unset switch apart from one set to the empty string
# (docs/linux.md promises the marker for every switch launch.ini may set).
# Nothing in the throwaway package sets them, and the AMD branch sets no
# upscaler without an FSR library, so all six are unset here.
# An AMD run with no FSR library in the throwaway package: the branch sets no
# upscaler, so all six stay unset and the table must mark them.
print_env_amd_unset() {
  (
    cd "$PKG" || exit 1
    env -u LARP_UPSCALER -u LARP_UPSCALER_SCALE -u LARP_FRAME_GENERATION \
      -u LARP_FRAME_GENERATOR -u LARP_REFLEX -u LARP_DISPLAY_MODE \
      LARP_LINUX_CONFIG="$PKG/linux.env" LARP_LINUX_DATA="$WORK/data" \
      LARP_LINUX_CACHE="$WORK/cache" WINEPREFIX="$WORK/pfx" PROTONPATH="$PKG/proton" \
      LARP_GAME_EXE="$PKG/game.exe" LARP_PRELOAD_THREADS=1 \
      bash linux/run.sh --print-env --gpu amd 2>&1
  )
}

rc=0
table_out="$(print_env_amd_unset)" || rc=$?
assert_eq "the unset table still prints" "0" "$rc"
for key in LARP_UPSCALER LARP_UPSCALER_SCALE LARP_FRAME_GENERATION \
  LARP_FRAME_GENERATOR LARP_REFLEX LARP_DISPLAY_MODE; do
  assert_eq "the $key line exists" "1" "$(printf '%s\n' "$table_out" | grep -c "^$key:")"
  assert_eq "$key unset is marked (unset)" "(unset)" "$(printed_value "$key" "$table_out")"
done

# The unset case the same way: the key must be reported as `(unset)`, and a run
# that printed nothing would otherwise look identical.
rc=0
unset_out="$(print_env env -u LARP_UMA)" || rc=$?
assert_eq "a switch nothing sets still prints" "0" "$rc"
assert_eq "the unset switch's line is there" "1" "$(printf '%s\n' "$unset_out" | grep -c '^LARP_UMA:')"
assert_eq "a switch nothing sets is marked (unset)" "(unset)" "$(printed_value LARP_UMA "$unset_out")"

# What the loader is really called with. A stub package, copied from the
# throwaway one above, replaces larp_load_launch_ini with a function that
# records its arguments: run.sh sources linux/common.sh before it calls the
# loader, so a definition appended to the copy is the one that runs.
stub_pkg="$WORK/package.stub"
cp -a "$PKG" "$stub_pkg"
stub_pkg="$(cd "$stub_pkg" && pwd -P)"
cat >> "$stub_pkg/linux/common.sh" <<'STUB'

# Records one line per call: how many files were offered, and which, in order.
larp_load_launch_ini() {
  printf 'call %d %s\n' "$#" "$*" >> "${LARP_INI_CALLS:?}"
}
STUB
ini_calls="$WORK/ini-calls"

# LARP_LINUX_CONFIG=/dev/null says "read no configuration at all", the same
# opt-out larp_load_config takes for linux.env. Then nothing is looked for: not
# the packaged launch.ini, and not one in the folder the configured path sits
# in (/dev/null's parent), so the loader must not be called at all.
: > "$ini_calls"
status=0
(
  cd "$stub_pkg" || exit 1
  LARP_INI_CALLS="$ini_calls" LARP_LINUX_CONFIG=/dev/null \
  LARP_LINUX_DATA="$WORK/data" LARP_LINUX_CACHE="$WORK/cache" \
  WINEPREFIX="$WORK/pfx" PROTONPATH="$stub_pkg/proton" \
  LARP_GAME_EXE="$stub_pkg/game.exe" LARP_PRELOAD_THREADS=1 \
  bash linux/run.sh --print-env > /dev/null 2>&1
) || status=$?
assert_eq "a launch with no configuration still runs" "0" "$status"
assert_eq "no loader call when the sentinel selects no configuration" "0" \
  "$(grep -c . "$ini_calls")"

# An ordinary configuration offers both candidates, the user's first: a copy
# beside linux.env wins over the packaged one, and the packaged one still backs
# every switch the user did not name.
: > "$ini_calls"
status=0
(
  cd "$stub_pkg" || exit 1
  LARP_INI_CALLS="$ini_calls" LARP_LINUX_CONFIG="$stub_pkg/linux.env" \
  LARP_LINUX_DATA="$WORK/data" LARP_LINUX_CACHE="$WORK/cache" \
  WINEPREFIX="$WORK/pfx" PROTONPATH="$stub_pkg/proton" \
  LARP_GAME_EXE="$stub_pkg/game.exe" LARP_PRELOAD_THREADS=1 \
  bash linux/run.sh --print-env > /dev/null 2>&1
) || status=$?
assert_eq "a launch with a configuration still runs" "0" "$status"
assert_eq "one loader call, both candidates, the user's first" \
  "call 2 $stub_pkg/launch.ini $stub_pkg/linux/launch.ini" "$(cat "$ini_calls")"

if [[ "$FAILED" -eq 0 ]]; then
  printf 'All launch.ini tests passed.\n'
fi
exit "$FAILED"
