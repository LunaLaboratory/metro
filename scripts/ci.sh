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
VERIFY_ROOT=${CARGO_TARGET_DIR:-${TMPDIR:-/tmp}}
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

step "cargo-deny"
cargo deny check

step "cargo-audit"
cargo audit

printf '\nCI: all checks passed\n'
