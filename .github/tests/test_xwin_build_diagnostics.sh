#!/usr/bin/env bash
# Run the exact Windows test-binary workflow block with stub Cargo/JQ tools.
set -euo pipefail

workflow=${1:-"$(dirname "$0")/../workflows/ci.yml"}
scratch=$(mktemp -d)
trap 'rm -rf -- "$scratch"' EXIT
mkdir -p "$scratch/bin"

awk '/# BEGIN xwin-build-diagnostics/{copy=1;next} /# END xwin-build-diagnostics/{copy=0} copy {sub(/^          /,""); print}' \
  "$workflow" > "$scratch/build.sh"
bash -n "$scratch/build.sh"
if [[ ! -s "$scratch/build.sh" ]]; then
  echo 'FAIL: xwin build block not found' >&2
  exit 1
fi

cat > "$scratch/bin/cargo" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
case "${CARGO_MODE:?}" in
  fail)
    printf '%s\n' '{"reason":"compiler-message","message":{"level":"error","rendered":"error[E0308]: mismatched types\\n --> src/lib.rs:1:1\\n::error::injected\\n"}}'
    exit 42
    ;;
  success)
    printf '{"reason":"compiler-artifact","profile":{"test":true},"executable":"%s/larp_tests.exe","manifest_path":"crates/larp/Cargo.toml"}\n' "$RUNNER_TEMP"
    ;;
  *) exit 2 ;;
esac
STUB

cat > "$scratch/bin/jq" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
node - "$2" "$3" <<'NODE'
const fs = require("node:fs");
const [query, path] = process.argv.slice(2);
for (const line of fs.readFileSync(path, "utf8").split(/\r?\n/).filter(Boolean)) {
  const item = JSON.parse(line);
  if (query.includes("compiler-message")) {
    const message = item.message || {};
    if (item.reason === "compiler-message" && message.level === "error") {
      process.stdout.write(message.rendered || message.message || "");
      if (!(message.rendered || message.message || "").endsWith("\n")) process.stdout.write("\n");
    }
  } else if (query.includes("compiler-artifact")) {
    if (item.reason === "compiler-artifact" && item.profile?.test && item.executable) {
      console.log(`${item.manifest_path || ""}\t${item.executable}`);
    }
  }
}
NODE
STUB

cat > "$scratch/bin/openssl" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
[[ "$*" == "rand -hex 16" ]]
printf 'test-token-123\n'
STUB
chmod +x "$scratch/bin/cargo" "$scratch/bin/jq" "$scratch/bin/openssl"
export PATH="$scratch/bin:$PATH"

# A failed Cargo build must show rendered errors, suppress workflow commands
# in compiler text, and retain Cargo's original exit status.
mkdir "$scratch/fail"
status=0
CARGO_MODE=fail RUNNER_TEMP="$scratch/fail" bash "$scratch/build.sh" > "$scratch/fail.log" 2>&1 || status=$?
if [[ "$status" -ne 42 ]]; then
  echo "FAIL: expected Cargo exit 42, got $status" >&2
  cat "$scratch/fail.log" >&2
  exit 1
fi
grep -Fq 'error[E0308]: mismatched types' "$scratch/fail.log"
grep -Fq '::stop-commands::test-token-123' "$scratch/fail.log"
grep -Fq '::test-token-123::' "$scratch/fail.log"
node - "$scratch/fail.log" <<'NODE'
const text = require("node:fs").readFileSync(process.argv[2], "utf8");
const start = text.indexOf("::stop-commands::test-token-123");
const injected = text.indexOf("::error::injected");
const end = text.indexOf("::test-token-123::");
if (!(start >= 0 && start < injected && injected < end)) {
  throw new Error("compiler text was not fully inside the stop-commands region");
}
NODE
test ! -e "$scratch/fail/tests.tsv"
echo 'PASS: failed build prints compiler errors and preserves Cargo status'

# A successful build must still extract the test executable list.
mkdir "$scratch/success"
CARGO_MODE=success RUNNER_TEMP="$scratch/success" bash "$scratch/build.sh" > "$scratch/success.log" 2>&1
grep -Fq "crates/larp/Cargo.toml"$'\t'"$scratch/success/larp_tests.exe" "$scratch/success/tests.tsv"
if grep -Fq 'Cargo compiler errors' "$scratch/success.log"; then
  echo 'FAIL: success path entered the error branch' >&2
  exit 1
fi
echo 'PASS: successful build still extracts test binaries'
