#!/bin/sh
set -eu

# v0.1 CI. Run from projects/software/metro.
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo test -p metro-core --features fault --locked

# D5: fault hooks must not be linked into the release binary.
"$(dirname "$0")/check-no-fault.sh"

# R10: deterministic decode fuzz (1M iterations).
cargo run --release -p metro-fuzz --locked -- 1000000

# v0.3 performance regression gate (smoke, 2k files).
sh scripts/perf-gate.sh 2000

# Layer-aware verification: behaviour, adversarial input, invariants, crash.
if command -v python3 >/dev/null 2>&1; then
    VERIFY_ROOT=${CARGO_TARGET_DIR:-${TMPDIR:-/tmp}}
    VERIFY_STRICT=1 sh scripts/verify.sh v0.1-base "$VERIFY_ROOT/verify-v0.1-base"
    VERIFY_STRICT=1 sh scripts/verify.sh v0.2-line "$VERIFY_ROOT/verify-v0.2-line"
    VERIFY_STRICT=1 sh scripts/verify.sh v0.2-line-extreme "$VERIFY_ROOT/verify-v0.2-line-extreme"
    VERIFY_STRICT=1 sh scripts/verify.sh v0.2.5-signing "$VERIFY_ROOT/verify-v0.2.5-signing"
    VERIFY_STRICT=1 sh scripts/verify.sh v0.3-storage "$VERIFY_ROOT/verify-v0.3-storage"
    VERIFY_STRICT=1 sh scripts/verify.sh v0.3-merge "$VERIFY_ROOT/verify-v0.3-merge"
    VERIFY_STRICT=1 sh scripts/verify.sh v0.3-remote "$VERIFY_ROOT/verify-v0.3-remote"
    VERIFY_STRICT=1 sh scripts/verify.sh v0.3-reset "$VERIFY_ROOT/verify-v0.3-reset"
else
    echo "python3 not installed; verification specs skipped"
fi

if command -v cargo-deny >/dev/null 2>&1; then
    cargo deny check
else
    echo "cargo-deny not installed; skipped"
fi
