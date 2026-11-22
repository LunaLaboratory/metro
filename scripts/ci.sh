#!/bin/sh
# metro CI: the single source of truth for PR/push verification.
#
#   sh scripts/ci.sh
#
# Runs in WSL2 Ubuntu (ext4). The Windows wrapper is scripts/ci-wsl.ps1.
# Dependency auditing is mandatory: install the tools instead of skipping them.
set -eu

cd "$(dirname "$0")/.."

step() {
    printf '\n== %s ==\n' "$1"
}

require() {
    if ! command -v "$1" >/dev/null 2>&1; then
        cat >&2 <<EOF
CI requires '$1', which is not installed.

Install the audit tools once (they do not belong to the repository):

    cargo install cargo-deny --locked
    cargo install cargo-audit --locked

CI no longer skips missing tools: a green run must prove that the dependency
graph was checked.
EOF
        exit 127
    fi
}

require python3
require cargo-deny
require cargo-audit

# The v0.3-addon spec drives a real Node addon. Node 22 is the supported floor.
if ! command -v node >/dev/null 2>&1; then
    cat >&2 <<EOF
CI requires 'node' (>= 22) for the v0.3-addon spec.

Install it once, then re-run CI. The spec skips without Node, and a strict
run would report 0/100, so CI refuses to start instead of going green blind.
EOF
    exit 127
fi

NODE_MAJOR=$(node -p 'process.versions.node.split(".")[0]')
if [ "$NODE_MAJOR" -lt 22 ]; then
    echo "CI requires Node 22 or newer (found $(node --version))." >&2
    exit 127
fi

# Crash-layer verification (L4) is mandatory: a green run must not silently
# skip the syscall/crash checks. Install strace (or run the L4 job in a
# container/root environment that has it).
if ! command -v strace >/dev/null 2>&1; then
    cat >&2 <<EOF
CI requires 'strace' for the L4 crash checks.

Install it (Debian/Ubuntu: sudo apt install strace) or run CI in an
environment that provides it. Set METRO_NO_STRACE=1 only for a non-safety
smoke run; the canonical gate must keep it.
EOF
    if [ "${METRO_NO_STRACE:-0}" != "1" ]; then
        exit 127
    fi
fi

export METRO_USER_NAME=${METRO_USER_NAME:-ci}
export METRO_USER_EMAIL=${METRO_USER_EMAIL:-ci@example.com}
export LC_ALL=C
export TZ=UTC
export NO_COLOR=1

step "format"
cargo fmt --all -- --check

step "clippy"
cargo clippy --workspace --all-targets --locked -- -D warnings

step "write boundary (V4)"
python3 scripts/check-write-boundary.py --self-test
sh scripts/check-write-boundary.sh

step "storage read-only (V5)"
python3 scripts/check-storage-readonly.py --self-test
python3 scripts/check-storage-readonly.py

step "workspace tests"
cargo test --workspace --locked

step "fault feature tests"
cargo test -p metro-core --features fault --locked

step "release binary has no fault hooks"
sh scripts/check-no-fault.sh

step "decode fuzz (1M)"
cargo run --release -p metro-fuzz --locked -- 1000000

step "performance gate (2k)"
sh scripts/perf-gate.sh 2000

# Cross-check is a release gate (D27), not part of every CI run: it needs the
# aarch64 target and gcc-aarch64-linux-gnu. Set METRO_CROSS=1 before a release.
if [ "${METRO_CROSS:-0}" = "1" ]; then
    step "aarch64 cross-check"
    sh scripts/cross-check.sh
fi

step "verification specs"
# v0.3-remote is paused while the remote/origin CLI is disabled
# (REMOTE_CLI_ENABLED = false in metro-cli). Re-enable both together.
VERIFY_ROOT=${CARGO_TARGET_DIR:-${TMPDIR:-/tmp}}/verify-ci
rm -rf "$VERIFY_ROOT"
mkdir -p "$VERIFY_ROOT"
if command -v strace >/dev/null 2>&1; then
    export VERIFY_REQUIRE_L4=1
else
    export VERIFY_REQUIRE_L4=0
fi
for spec in \
    v0.1-base \
    v0.2-line \
    v0.2-line-extreme \
    v0.2.5-signing \
    v0.3-storage \
    v0.3-merge \
    v0.3-reset \
    v0.3-view \
    v0.3-package \
    v0.3-addon
do
    VERIFY_STRICT=1 sh scripts/verify.sh "$spec" "$VERIFY_ROOT/verify-$spec"
done

step "official trust spec (debug override)"
# METRO_OFFICIAL_KEYS / METRO_OFFICIAL_ALLOWLIST are debug-only overrides.
cargo build --locked -p metro-cli
METRO_BIN="${CARGO_TARGET_DIR:-target}/debug/metro" VERIFY_STRICT=1 VERIFY_REQUIRE_L4=0 \
    sh scripts/verify.sh v0.3-official "$VERIFY_ROOT/verify-v0.3-official"

if [ "${METRO_REMOTE:-0}" = "1" ]; then
    step "remote spec (opt-in)"
    VERIFY_STRICT=1 sh scripts/verify.sh v0.3-remote "$VERIFY_ROOT/verify-v0.3-remote"
fi

step "Headshot-Exam"
python3 verify/headshot.py --self-test
python3 verify/headshot.py --root "$VERIFY_ROOT"

step "verification selftest"
OUT="$VERIFY_ROOT/verify-selftest" sh scripts/verify-selftest.sh

if [ "${METRO_COVERAGE:-0}" = "1" ]; then
    step "coverage"
    sh scripts/coverage.sh
fi

if [ "${METRO_POWERLOSS:-0}" = "1" ]; then
    step "unsafe power-loss matrix (opt-in)"
    sh scripts/powerloss-unsafe.sh "${METRO_POWERLOSS_ROUNDS:-10}"
fi

step "cargo-deny"
cargo deny check

step "cargo-audit"
cargo audit

printf '\nCI: all checks passed\n'
