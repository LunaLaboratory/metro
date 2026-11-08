#!/bin/sh
# Performance regression gate (smoke by default).
#
#   sh scripts/perf-gate.sh [files]
#
# Default 2000 files. Use 10000 for the full gate, 100000 for tracking only.
# Run from projects/software/metro after `cargo build --release -p metro-cli`.
set -eu

FILES=${1:-2000}
ROOT=${TMPDIR:-/tmp}/metro-perf-gate
REPO="$ROOT/repo"
BIN=${METRO_BIN:-${CARGO_TARGET_DIR:-target}/release/metro}

rm -rf "$ROOT"
mkdir -p "$REPO"
cd "$REPO"

dirs=20
per_dir=$(( (FILES + dirs - 1) / dirs ))
i=0
while [ "$i" -lt "$FILES" ]; do
    d=$(( i / per_dir ))
    mkdir -p "d$d"
    printf 'file %s\n' "$i" > "d$d/f$i.txt"
    i=$(( i + 1 ))
done

export METRO_USER_NAME=perf
export METRO_USER_EMAIL=perf@example.com

now_ns() { date +%s%N; }

"$BIN" init >/dev/null

t0=$(now_ns); "$BIN" add . >/dev/null; t1=$(now_ns); add_ms=$(( (t1 - t0) / 1000000 ))
t0=$(now_ns); "$BIN" commit -m "perf gate" >/dev/null; t1=$(now_ns); commit_ms=$(( (t1 - t0) / 1000000 ))
t0=$(now_ns); "$BIN" status --short >/dev/null; t1=$(now_ns); status_ms=$(( (t1 - t0) / 1000000 ))
t0=$(now_ns); "$BIN" fsck >/dev/null; t1=$(now_ns); fsck_ms=$(( (t1 - t0) / 1000000 ))
t0=$(now_ns); "$BIN" add . >/dev/null; t1=$(now_ns); readd_ms=$(( (t1 - t0) / 1000000 ))

fsck_exit=0
"$BIN" fsck >/dev/null || fsck_exit=$?

echo "{\"files\":$FILES,\"add_ms\":$add_ms,\"commit_ms\":$commit_ms,\"status_ms\":$status_ms,\"fsck_ms\":$fsck_ms,\"readd_ms\":$readd_ms,\"fsck_exit\":$fsck_exit}"

# Thresholds are generous and only apply to the smoke dataset (<= 2000 files).
if [ "$FILES" -le 2000 ]; then
    failed=0
    [ "$fsck_exit" -eq 0 ] || { echo "gate: fsck failed" >&2; failed=1; }
    [ "$add_ms" -lt 120000 ] || { echo "gate: initial add too slow (${add_ms} ms)" >&2; failed=1; }
    [ "$commit_ms" -lt 3000 ] || { echo "gate: commit too slow (${commit_ms} ms)" >&2; failed=1; }
    [ "$status_ms" -lt 2000 ] || { echo "gate: status too slow (${status_ms} ms)" >&2; failed=1; }
    [ "$fsck_ms" -lt 10000 ] || { echo "gate: fsck too slow (${fsck_ms} ms)" >&2; failed=1; }
    exit "$failed"
fi

# For larger datasets report only; the v0.3 targets are tracked separately.
exit "$fsck_exit"
