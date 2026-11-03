#!/bin/sh
set -eu

# v0.1 CI. Run from projects/software/metro.
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --locked
cargo test -p metro-core --features fault --locked

if command -v cargo-deny >/dev/null 2>&1; then
    cargo deny check
else
    echo "cargo-deny not installed; skipped"
fi
