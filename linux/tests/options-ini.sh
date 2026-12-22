#!/usr/bin/env bash
# Tests larp_options_ini (linux/common.sh), the reader run.sh takes the
# frame-rate cap and the stream budget from options.ini with, and
# larp_has_stream_budget, the guard that keeps run.sh from passing the budget a
# second time when the caller named one. Also checks what run.sh prints while
# it assembles the command line. Needs no title, no real Proton and no network.
#
#   ./linux/tests/options-ini.sh
#
# No `set -e`: a failed assertion must not stop the ones after it.
set -uo pipefail

TESTS_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd -P)"
COMMON_SH="$TESTS_DIR/../common.sh"

WORK="$(cd "$(mktemp -d)" && pwd -P)"
trap 'rm -rf "$WORK"' EXIT

# shellcheck source=/dev/null
source "$COMMON_SH"

# A launch below is decided by options.ini and by what this suite names, not by
# a LARP_* value inherited from the shell that runs it: `LARP_FRAME_RATE=144
# ./linux/tests/options-ini.sh` would otherwise decide the cap before the file
# is read. common.sh's own LARP_* arrays are left alone: they are the launcher's
# data, not a user's choice.
for name in "${!LARP_@}"; do
  if [[ "$(declare -p "$name" 2>/dev/null)" == declare\ -a* ]]; then
    continue
  fi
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

# The package's own options.ini, as the launchers ship it.
cat > "$WORK/options.ini" <<'EOF'
; What series-x.cmd and series-s.cmd start the game with: read at each launch.

; Frames a second the game aims for: 30, 40, 60.
frame_rate = 60

; The game's budget for streamed textures and geometry in MB.
stream_budget = 2500
EOF

assert_eq "frame_rate with spaces around =" "60" "$(larp_options_ini "$WORK" frame_rate)"
assert_eq "stream_budget with spaces around =" "2500" "$(larp_options_ini "$WORK" stream_budget)"

# A key the file does not name, and a file that is not there: nothing.
assert_eq "a key that is not there" "" "$(larp_options_ini "$WORK" card_budget)"
assert_eq "no options.ini at all" "" "$(larp_options_ini "$WORK/not-there" frame_rate)"

# A value with a comment after it, and a key that only starts with another's
# name, are the file's business, not the value's.
cat > "$WORK/options.ini" <<'EOF'
frame_rate = 30 ; the menu's 30, not 60
stream_budget_extra = 1
stream_budget = default
EOF
assert_eq "a comment after the value" "30" "$(larp_options_ini "$WORK" frame_rate)"
assert_eq "a longer key is not this one" "default" "$(larp_options_ini "$WORK" stream_budget)"

# The file has no sections: a key under a `[section]` header (as a settings
# export's `[menu]`) is not options.ini's, whether it comes before or after.
cat > "$WORK/options.ini" <<'EOF'
frame_rate = 40
[menu]
stream_budget = 4000
frame_rate = 30
EOF
assert_eq "a key under [menu] is skipped" "" "$(larp_options_ini "$WORK" stream_budget)"
assert_eq "the top-level key wins over a later [menu] one" "40" "$(larp_options_ini "$WORK" frame_rate)"
cat > "$WORK/options.ini" <<'EOF'
[settings]
stream_budget = 1000
EOF
assert_eq "a key in an earlier unrelated section is skipped" "" "$(larp_options_ini "$WORK" stream_budget)"

# As launch.ps1: `#` comments too, keys in any case, the last value wins.
cat > "$WORK/options.ini" <<'EOF'
# a comment
Frame_Rate = 30
frame_rate = 60 # the second one
EOF
assert_eq "# comments, any case, last value wins" "60" "$(larp_options_ini "$WORK" frame_rate)"

# An options.ini copied from a Windows install keeps its CRLF line ends.
printf 'frame_rate = 40\r\nstream_budget = 2000\r\n' > "$WORK/options.ini"
assert_eq "CRLF: frame_rate" "40" "$(larp_options_ini "$WORK" frame_rate)"
assert_eq "CRLF: stream_budget" "2000" "$(larp_options_ini "$WORK" stream_budget)"

# An options.ini saved by Notepad or PowerShell 5.1 starts with a UTF-8 byte
# order mark. It is not a space, so without it taken off the first line is read
# as a name that is not a key, and a `[section]` header on line 1 does not stop
# the sections below it.
printf '\xef\xbb\xbfframe_rate = 40\nstream_budget = 2000\n' > "$WORK/options.ini"
assert_eq "BOM: the first key is read" "40" "$(larp_options_ini "$WORK" frame_rate)"
assert_eq "BOM: the second key is read" "2000" "$(larp_options_ini "$WORK" stream_budget)"
printf '\xef\xbb\xbf[menu]\nstream_budget = 4000\n' > "$WORK/options.ini"
assert_eq "BOM: a leading section header still suppresses its keys" "" \
  "$(larp_options_ini "$WORK" stream_budget)"
printf '\xef\xbb\xbf\xef\xbb\xbfframe_rate = 41\n\xef\xbb\xbfframe_rate = 99\n' > "$WORK/options.ini"
assert_eq "repeated leading BOM: do not strip a marker of a later key" "41" "$(larp_options_ini "$WORK" frame_rate)"
printf '\xef\xbb\xbf\xef\xbb\xbf[menu]\nstream_budget = 4000\n' > "$WORK/options.ini"
assert_eq "repeated BOM: the first section still suppresses its keys" "" "$(larp_options_ini "$WORK" stream_budget)"

# Spaces around the `=` are not part of the value; spaces inside one are, as in
# launch.ps1. `frame_rate = 3 0` is not 30: the caller who reads the value has
# to reject it rather than read a number the user never wrote.
printf 'frame_rate = 3 0\nstream_budget = 2 500\n' > "$WORK/options.ini"
assert_eq "spaces inside a value stay part of it" "3 0" "$(larp_options_ini "$WORK" frame_rate)"
assert_eq "spaces inside a budget stay part of it" "2 500" \
  "$(larp_options_ini "$WORK" stream_budget)"

# A line with a key and no `=` is not an option; launch.ps1 refuses it.
printf 'frame_rate\nstream_budget = 1500\n' > "$WORK/options.ini"
assert_eq "a key without a value is not read" "" "$(larp_options_ini "$WORK" frame_rate)"
assert_eq "the line after it is still read" "1500" "$(larp_options_ini "$WORK" stream_budget)"

# The last line without a newline is still read.
printf 'frame_rate = 60\nstream_budget = 2048' > "$WORK/options.ini"
assert_eq "last line without a newline" "2048" "$(larp_options_ini "$WORK" stream_budget)"

# A budget the caller passed themselves wins over options.ini's, and Clap takes
# the flag in both forms, so both have to be recognised: passed twice, clap
# rejects the whole command line.
assert_eq "the separate form counts" "0" "$(larp_has_stream_budget --stream-budget 1800; printf '%s' "$?")"
assert_eq "the equals form counts" "0" "$(larp_has_stream_budget --stream-budget=1800; printf '%s' "$?")"
assert_eq "a budget passed after other arguments counts" "0" \
  "$(larp_has_stream_budget run Z:\\game.exe --execute --card-budget 4000 --stream-budget=1800; printf '%s' "$?")"
assert_eq "no budget passed" "1" "$(larp_has_stream_budget run Z:\\game.exe --execute --card-budget 4000; printf '%s' "$?")"
assert_eq "a flag that only starts with the name" "1" "$(larp_has_stream_budget --stream-budgetx 1800; printf '%s' "$?")"
assert_eq "no arguments at all" "1" "$(larp_has_stream_budget; printf '%s' "$?")"

# Past `--` the rest belongs to the title, not to larp: clap hands those
# arguments on untouched. A flag there is not the launcher's budget to step
# aside for, so options.ini's still goes in.
assert_eq "a title argument past -- is not larp's flag" "1" \
  "$(larp_has_stream_budget run Z:\\game.exe --execute -- --stream-budget 1800; printf '%s' "$?")"

# The command line run.sh builds goes into the batch file it hands Proton, not
# to the terminal. A leftover debug dump of it would print on every launch, so
# the launcher's own output is checked here rather than only the helpers: a
# throwaway package (a fake larp.exe, a fake Proton directory) is enough,
# because --print-env stops before anything is launched.
PKG="$WORK/package"
mkdir -p "$PKG/linux" "$PKG/bin" "$PKG/proton"
cp "$TESTS_DIR/../run.sh" "$PKG/linux/run.sh"
cp "$COMMON_SH" "$PKG/linux/common.sh"
printf 'binary fixture\n' > "$PKG/bin/larp.exe"
touch "$PKG/proton/proton" "$PKG/game.exe"

# The diagnostic on a throwaway package: run.sh prints LARP_PRELOAD_THREADS as
# `${LARP_PRELOAD_THREADS:-}`, so an unset switch prints empty instead of
# stopping under `set -u`. Nothing here forces a value -- forcing one would hide
# a regression back to a bare expansion, which is what a launch that configures
# only a frame-rate cap would hit.
pkg_print_env() {
  local status=0
  (
    cd "$PKG" || exit 1
    LARP_LINUX_CONFIG=/dev/null \
    LARP_LINUX_DATA="$WORK/data" LARP_LINUX_CACHE="$WORK/cache" \
    WINEPREFIX="$WORK/pfx" PROTONPATH="$PKG/proton" \
    LARP_GAME_EXE="$PKG/game.exe" \
    bash linux/run.sh --print-env "$@" 2>&1
  ) > "$WORK/print-env.out" || status=$?
  if [[ "$status" -ne 0 ]]; then
    printf 'pkg_print_env: run.sh exited %s\n' "$status" >&2
  fi
  cat "$WORK/print-env.out"
  return "$status"
}

status=0
out="$(pkg_print_env -- --console series-s)" || status=$?
assert_eq "--print-env on a throwaway package" "0" "$status"
assert_eq "the launcher prints no argument dump" "0" "$(printf '%s\n' "$out" | grep -c 'ARGS:')"
assert_eq "--print-env names LARP_PRELOAD_THREADS" "1" \
  "$(printf '%s\n' "$out" | grep -c '^LARP_PRELOAD_THREADS:')"

# The command line run.sh assembles for larp.exe is what reaches the title, so
# it is tested on the argv itself rather than on the helpers: a stub `umu-run` reads
# the batch file the launcher writes and replays its larp.exe line against a
# fake larp.exe that records what it was given. No Proton, no title, no network.
STUBS="$PKG/stubs"
mkdir -p "$STUBS"
cat > "$STUBS/larp.exe" <<'EOF'
#!/usr/bin/env bash
printf '%s\n' "$@" > "$LARP_ARGV_FILE"
printf '%s\n' "${LARP_FRAME_RATE-unset}" > "$LARP_ARGV_FILE.frame_rate"
EOF
cat > "$STUBS/umu-run" <<'EOF'
#!/usr/bin/env bash
# The launcher calls: umu-run cmd /c Z:\...\larp-launch.XXXXXX.cmd
# Replays the batch's larp.exe line so the argv can be recorded on the host.
[[ "${1:-}" == "cmd" ]] && shift
[[ "${1:-}" == "/c" ]] && shift
batch="${1//\\//}"
batch="${batch#Z:}"
line="$(grep -m1 '^"' "$batch")"
line="${line%% > *}"        # drop the redirect to play.log
line="${line//\\//}"        # replay on the host, so wine paths become unix paths
line="${line//Z:/}"         # and have no drive letter left
eval "set -- $line"
shift                       # token 1 is larp.exe itself; the argv is what follows
"$STUBS/larp.exe" "$@"
EOF
chmod +x "$STUBS/larp.exe" "$STUBS/umu-run"

printf 'frame_rate = 60\nstream_budget = 2500\n' > "$PKG/options.ini"

# The argv the launcher passed, one token per line, the game path left out
# because it is the throwaway package's own path. run.sh reads options.ini from
# the package root, which is why options.ini is written there.
launch_argv() {
  # Nothing is forced here: a switch the user never set stays unset, which is
  # the state `set -u` in run.sh must survive. Both records are removed first
  # and the launch's exit status is taken: a launcher that dies or writes
  # nothing must fail the check, not report the previous launch's argv or frame
  # rate.
  local status=0
  rm -f "$WORK/argv.txt" "$WORK/argv.txt.frame_rate"
  # shellcheck disable=SC2016  # $PKG and $@ are the inner shell's.
  env PATH="$STUBS:$PATH" STUBS="$STUBS" PKG="$PKG" LARP_ARGV_FILE="$WORK/argv.txt" \
    LARP_LINUX_CONFIG="$PKG/linux.env" LARP_LINUX_DATA="$WORK/data" \
    LARP_LINUX_CACHE="$WORK/cache" WINEPREFIX="$WORK/pfx" PROTONPATH="$PKG/proton" \
    LARP_GAME_EXE="$PKG/game.exe" \
    bash -c 'cd "$PKG" && bash linux/run.sh --no-tail "$PKG/game.exe" -- "$@"' _ "$@" \
    > "$WORK/launch.out" 2>&1 || status=$?
  if [[ "$status" -ne 0 ]]; then
    printf 'launch_argv: run.sh exited %s\n' "$status" >&2
    return "$status"
  fi
  if [[ ! -f "$WORK/argv.txt" ]]; then
    printf 'launch_argv: the launch wrote no argv record\n' >&2
    return 1
  fi
  sed -E 's|^.*/game\.exe$|<game>|' "$WORK/argv.txt"
}
# options.ini alone: the budget reaches the title once, right after --execute.
assert_eq "argv: options.ini's budget" \
  "run
<game>
--execute
--stream-budget
2500
--console
series-s" \
  "$(launch_argv --console series-s)"

# A budget the caller passed in the separate form wins, and the launcher's own
# is not added, so clap is never handed the flag twice.
assert_eq "argv: caller's separate form" \
  "run
<game>
--execute
--console
series-s
--stream-budget
1800" \
  "$(launch_argv --console series-s --stream-budget 1800)"

# The equals form is the same flag to clap, so it steps aside too.
assert_eq "argv: caller's equals form" \
  "run
<game>
--execute
--console
series-s
--stream-budget=1800" \
  "$(launch_argv --console series-s --stream-budget=1800)"

# A caller who only names a card budget still gets options.ini's stream budget.
assert_eq "argv: caller's card budget, options.ini budget still applied" \
  "run
<game>
--execute
--stream-budget
2500
--console
series-s
--card-budget
4000" \
  "$(launch_argv --console series-s --card-budget 4000)"

# Never twice, whichever form the caller used. The status is read before the
# count, so an empty argv from a launcher that died cannot read as "once".
status=0
once="$(launch_argv --console series-s --stream-budget=1800)" || status=$?
assert_eq "the caller's equals form: the launcher exits 0" "0" "$status"
assert_eq "argv: the budget is passed exactly once" "1" "$(printf '%s\n' "$once" | grep -c -- '--stream-budget')"

# The frame rate reaches larp.exe in its environment, not its argv.
launched_frame_rate() {
  if [[ ! -f "$WORK/argv.txt.frame_rate" ]]; then
    printf 'no frame-rate record from the launch\n' >&2
    return 1
  fi
  cat "$WORK/argv.txt.frame_rate"
}

# A file that names only a frame-rate cap, and nothing else set. Both probes
# read it with LARP_PRELOAD_THREADS unset: the diagnostic prints
# `${LARP_PRELOAD_THREADS:-}` and the launch leaves the switch unset, so a
# regression back to a bare expansion would stop here under `set -u` -- which
# forcing a value in either probe would have hidden.
printf 'frame_rate = 30\n' > "$PKG/options.ini"
status=0
diag="$(pkg_print_env -- --console series-s)" || status=$?
assert_eq "--print-env with only frame_rate configured" "0" "$status"
assert_eq "--print-env still names LARP_PRELOAD_THREADS, unset" "1" \
  "$(printf '%s\n' "$diag" | grep -c '^LARP_PRELOAD_THREADS:')"
status=0
launch_argv --console series-s > /dev/null || status=$?
assert_eq "a launch with only frame_rate configured exits 0" "0" "$status"
assert_eq "options.ini's frame_rate 30 reaches the launch" "30" "$(launched_frame_rate)"

# The control: an explicit environment cap overrules the file's, and a launch
# that decides on the environment alone still exits 0.
status=0
LARP_FRAME_RATE=40 launch_argv --console series-s > /dev/null || status=$?
assert_eq "LARP_FRAME_RATE over options.ini's 30: the launcher exits 0" "0" "$status"
assert_eq "LARP_FRAME_RATE overrules options.ini's 30" "40" "$(launched_frame_rate)"

# The argv of a launch that passes no budget at all: compared in full rather
# than counted, because `grep -c` on a piped launch says "0" when the launcher
# died or printed nothing -- a pass that proves nothing. Each one reads the
# launch's status first.
NO_BUDGET_ARGV="run
<game>
--execute
--console
series-s"

# Malformed values: the launcher warns, and the title gets its default.
printf 'frame_rate = 45\nstream_budget = lots\n' > "$PKG/options.ini"
status=0
argv="$(launch_argv --console series-s)" || status=$?
assert_eq "malformed values: the launcher exits 0" "0" "$status"
assert_eq "malformed stream_budget: no budget passed" "$NO_BUDGET_ARGV" "$argv"
assert_eq "malformed frame_rate: 60" "60" "$(launched_frame_rate)"
assert_eq "malformed values are warned about" "2" \
  "$(grep -cE 'frame_rate is 15, 20, 25, 30, 40 or 60, not "45"|stream_budget is default or a number of MB .*not "lots"' "$WORK/launch.out")"

# A budget with spaces inside it is the value as written, not the number it
# looks like: the launcher rejects it and passes none.
printf 'stream_budget = 2 500\n' > "$PKG/options.ini"
status=0
argv="$(launch_argv --console series-s)" || status=$?
assert_eq "a budget with spaces: the launcher exits 0" "0" "$status"
assert_eq "a budget with spaces: none passed" "$NO_BUDGET_ARGV" "$argv"

printf 'stream_budget = 0\n' > "$PKG/options.ini"
status=0
argv="$(launch_argv --console series-s)" || status=$?
assert_eq "a budget of 0: the launcher exits 0" "0" "$status"
assert_eq "a budget of 0 is malformed: none passed" "$NO_BUDGET_ARGV" "$argv"

# Defaults: `default` (any case, as launch.ps1 lowercases it), or no options.ini
# at all, passes no budget and runs at 60.
printf 'stream_budget = Default\n' > "$PKG/options.ini"
status=0
argv="$(launch_argv --console series-s)" || status=$?
assert_eq "stream_budget = Default: the launcher exits 0" "0" "$status"
assert_eq "stream_budget = Default: no budget passed" "$NO_BUDGET_ARGV" "$argv"
assert_eq "stream_budget = Default is not warned about" "0" \
  "$(grep -c 'stream_budget is default or a number of MB' "$WORK/launch.out")"
printf 'stream_budget = default\n' > "$PKG/options.ini"
status=0
argv="$(launch_argv --console series-s)" || status=$?
assert_eq "stream_budget = default: the launcher exits 0" "0" "$status"
assert_eq "stream_budget = default: no budget passed" "$NO_BUDGET_ARGV" "$argv"
rm -f "$PKG/options.ini"
status=0
argv="$(launch_argv --console series-s)" || status=$?
assert_eq "no options.ini: the launcher exits 0" "0" "$status"
assert_eq "no options.ini: no budget passed" "$NO_BUDGET_ARGV" "$argv"
assert_eq "no options.ini: 60" "60" "$(launched_frame_rate)"

# The CLI's own ceiling: larp.exe accepts a budget of 1..=1048576 MB
# (apps/larp/src/main.rs's parse_budget_mb) and refuses 1048577 at startup, so
# the launcher warns and passes nothing for one over it rather than handing the
# title a value it rejects.
printf 'stream_budget = 1048576\n' > "$PKG/options.ini"
assert_eq "argv: the CLI's ceiling reaches the title" \
  "run
<game>
--execute
--stream-budget
1048576
--console
series-s" \
  "$(launch_argv --console series-s)"
printf 'stream_budget = 1048577\n' > "$PKG/options.ini"
status=0
argv="$(launch_argv --console series-s)" || status=$?
assert_eq "one over the ceiling: the launcher exits 0" "0" "$status"
assert_eq "argv: one over the ceiling passes no budget" "$NO_BUDGET_ARGV" "$argv"
assert_eq "one over the ceiling is warned about" "1" \
  "$(grep -cE 'stream_budget is default or a number of MB from 1 to 1048576 .*not "1048577"' "$WORK/launch.out")"

# The menu's Frame-rate cap row offers 15, 20 and 25 as well (the row's choices
# in crates/larp-game/src/settings.rs), so options.ini may name them too.
for cap in 15 20 25; do
  printf 'frame_rate = %s\n' "$cap" > "$PKG/options.ini"
  status=0
  launch_argv --console series-s > /dev/null || status=$?
  assert_eq "options.ini's frame_rate $cap: the launcher exits 0" "0" "$status"
  assert_eq "options.ini's frame_rate $cap" "$cap" "$(launched_frame_rate)"
done

# An explicitly empty LARP_FRAME_RATE is no choice: run.sh's own check treats it
# as unset, so the file's cap still applies. The subshell keeps the empty value
# from leaking into the checks below.
printf 'frame_rate = 25\n' > "$PKG/options.ini"
status=0
(LARP_FRAME_RATE='' launch_argv --console series-s > /dev/null) || status=$?
assert_eq "an empty LARP_FRAME_RATE: the launcher exits 0" "0" "$status"
assert_eq "an empty LARP_FRAME_RATE does not win over options.ini" "25" "$(launched_frame_rate)"

# Precedence for the frame rate: the environment, then options.ini, then 60. A
# value inherited from the shell that runs this suite is cleared at the top of
# the file, so the two checks below decide on their own.
printf 'frame_rate = 40\n' > "$PKG/options.ini"
status=0
launch_argv --console series-s > /dev/null || status=$?
assert_eq "options.ini alone: the launcher exits 0" "0" "$status"
assert_eq "options.ini's frame_rate" "40" "$(launched_frame_rate)"
status=0
LARP_FRAME_RATE=30 launch_argv --console series-s > /dev/null || status=$?
assert_eq "LARP_FRAME_RATE set: the launcher exits 0" "0" "$status"
assert_eq "LARP_FRAME_RATE wins over options.ini" "30" "$(launched_frame_rate)"

if [[ "$FAILED" -eq 0 ]]; then
  printf 'All options.ini tests passed.\n'
fi
exit "$FAILED"
