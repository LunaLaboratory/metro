#!/bin/sh
# Nightly benchmark for the 100k corpus (warm or cold).
#
#   MODE=warm FILES=100000 REPEATS=3 sh scripts/nightly-bench.sh
#   sudo MODE=cold ... sh scripts/nightly-bench.sh
#
# Results: $OUT/<mode>/<UTC timestamp>/results.jsonl (baseline.py format).
# The comparison step is warn-only unless FAIL=1 is set.
set -eu

cd "$(dirname "$0")/.."

FILES=${FILES:-100000}
REPEATS=${REPEATS:-3}
MODE=${MODE:-warm}
THRESHOLD=${THRESHOLD:-20}
OUT=${OUT:-${CARGO_TARGET_DIR:-$HOME/metro-target}/bench-history}

case "$MODE" in
    warm | cold) ;;
    *)
        echo "MODE must be warm or cold (got: $MODE)" >&2
        exit 2
        ;;
esac

if [ "$MODE" = "cold" ] && [ "$(id -u)" -ne 0 ]; then
    echo "cold mode needs root so drop_caches works (run with sudo)" >&2
    exit 2
fi
if [ "$MODE" = "warm" ] && [ "$(id -u)" -eq 0 ]; then
    echo "warm mode must not run as root: baseline.py drops caches for cold ops when euid=0" >&2
    exit 2
fi

BIN=${METRO_BIN:-${CARGO_TARGET_DIR:-$HOME/metro-target}/release/metro}
export METRO_BIN="$BIN"

cargo build --release -p metro-cli

mkdir -p "$OUT/$MODE"
STAMP=$(date -u +%Y%m%dT%H%M%SZ)
DIR="$OUT/$MODE/$STAMP"

echo "nightly benchmark: mode=$MODE files=$FILES repeats=$REPEATS"
echo "output: $DIR"

python3 scripts/baseline.py \
    --vcs metro \
    --root "$OUT/work-$MODE" \
    --sizes "$FILES" \
    --repeats "$FILES:$REPEATS" \
    --out "$DIR" \
    --timeout 7200

if [ "${FAIL:-0}" = "1" ]; then
    python3 scripts/bench-compare.py --history "$OUT/$MODE" --threshold "$THRESHOLD" --fail
else
    python3 scripts/bench-compare.py --history "$OUT/$MODE" --threshold "$THRESHOLD"
fi
