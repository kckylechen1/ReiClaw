#!/usr/bin/env bash
# Exercise the real helper in an isolated repo; no Cargo work runs.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/repo/scripts/ci" "$tmp/bin"
cp "$root/scripts/ci/rust_quality_gate.sh" "$tmp/repo/scripts/ci/"
cat > "$tmp/bin/stub" <<'STUB'
#!/usr/bin/env bash
set -euo pipefail
name="${0##*/}"
event="$name${*:+ $*}"
printf '%s\n' "$event" >> "$TRACE"
if [ "$event" = "${FAIL_EVENT:-}" ]; then exit 7; fi
STUB
chmod +x "$tmp/bin/stub"
cp "$tmp/bin/stub" "$tmp/bin/cargo"
for gate in toolchain provider_dispatch; do
    cp "$tmp/bin/stub" "$tmp/repo/scripts/ci/${gate}_gate.sh"
done
export PATH="$tmp/bin:/usr/bin:/bin" TRACE="$tmp/trace"
export FAIL_EVENT=
cd "$tmp/repo"

fmt='cargo fmt --all -- --check'
correctness='cargo clippy --locked --workspace --all-targets --features reiclaw-runtime/heavy-tests -- -D clippy::correctness'
strict='cargo clippy --locked --workspace --all-targets --features ci-all -- -D warnings'
base=(toolchain_gate.sh "$fmt")
normal=("${base[@]}" "$correctness" provider_dispatch_gate.sh)
both=("${normal[@]}" "$strict")

run() {
    : > "$TRACE"
    status=0
    "$@" > "$tmp/output" 2>&1 || status=$?
}
check() {
    local expected_status="$1"
    shift
    if [ "$status" -ne "$expected_status" ]; then
        cat "$tmp/output" >&2
        echo "Expected exit $expected_status, got $status" >&2
        exit 1
    fi
    : > "$tmp/expected"
    if [ "$#" -gt 0 ]; then printf '%s\n' "$@" > "$tmp/expected"; fi
    diff -u "$tmp/expected" "$TRACE"
}

run ./scripts/ci/rust_quality_gate.sh
check 0 "${normal[@]}"
run ./scripts/ci/rust_quality_gate.sh --strict
check 0 "${base[@]}" "$strict" provider_dispatch_gate.sh
run ./scripts/ci/rust_quality_gate.sh --both
check 0 "${both[@]}"

# Every stage must stop the gate at the exact failing command.
for ((i=0; i<${#both[@]}; i++)); do
    FAIL_EVENT="${both[i]}"
    run ./scripts/ci/rust_quality_gate.sh --both
    check 7 "${both[@]:0:i+1}"
done
FAIL_EVENT=
run ./scripts/ci/rust_quality_gate.sh --unknown
check 2
run ./scripts/ci/rust_quality_gate.sh --strict --both
check 2

echo 'Rust quality gate orchestration tests passed.'
