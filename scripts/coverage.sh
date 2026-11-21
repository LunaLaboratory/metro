#!/bin/sh
# Optional coverage run. Requires cargo-llvm-cov:
#   cargo install cargo-llvm-cov --locked
set -eu
cd "$(dirname "$0")/.."
if ! command -v cargo-llvm-cov >/dev/null 2>&1; then
    cat >&2 <<EOF
coverage: cargo-llvm-cov is not installed.

    cargo install cargo-llvm-cov --locked
    sh scripts/coverage.sh
EOF
    exit 2
fi
OUT=${COVERAGE_OUT:-target/coverage}
mkdir -p "$OUT"
cargo llvm-cov --workspace --all-targets --lcov --output-path "$OUT/lcov.info"
cargo llvm-cov report --summary-only | tee "$OUT/summary.txt"
