#!/bin/sh
# Run a verification spec against the current release binary.
#
#   sh scripts/verify.sh [spec] [out-dir]
#   METRO_BIN=/path/to/metro sh scripts/verify.sh v0.2-line
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SPEC=${1:-v0.2-line}
OUT=${2:-"${TMPDIR:-/tmp}/metro-verify-$SPEC"}
BIN=${METRO_BIN:-"${CARGO_TARGET_DIR:-$ROOT/target}/release/metro"}

if [ ! -x "$BIN" ]; then
    echo "metro binary not found: $BIN" >&2
    echo "build it first (cargo build --release -p metro-cli) or set METRO_BIN" >&2
    exit 2
fi

PY=python3
if ! command -v "$PY" >/dev/null 2>&1; then
    PY=python
fi

if [ "${VERIFY_STRICT:-0}" = "1" ]; then
    if [ "${VERIFY_REQUIRE_L4:-0}" = "1" ]; then
        exec "$PY" "$ROOT/verify/run.py" run --spec "$SPEC" --bin "$BIN" --out "$OUT" --strict --require-l4
    fi
    exec "$PY" "$ROOT/verify/run.py" run --spec "$SPEC" --bin "$BIN" --out "$OUT" --strict
fi
exec "$PY" "$ROOT/verify/run.py" run --spec "$SPEC" --bin "$BIN" --out "$OUT"
