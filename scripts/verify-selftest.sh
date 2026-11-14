#!/bin/sh
# Verify the verification suite itself (reference + mutant sensitivity).
#
#   sh scripts/verify-selftest.sh [baseline-binary]
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
BIN=${METRO_BIN:-"${CARGO_TARGET_DIR:-$ROOT/target}/release/metro"}
OUT=${OUT:-"$ROOT/target/verify-selftest"}

if [ ! -x "$BIN" ]; then
    echo "metro binary not found: $BIN" >&2
    exit 2
fi

PY=python3
if ! command -v "$PY" >/dev/null 2>&1; then
    PY=python
fi

if [ "${1:-}" != "" ]; then
    exec "$PY" "$ROOT/verify/selftest/run_selftest.py" --bin "$BIN" --baseline "$1" --out "$OUT"
fi
exec "$PY" "$ROOT/verify/selftest/run_selftest.py" --bin "$BIN" --out "$OUT"
