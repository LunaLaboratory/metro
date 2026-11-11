#!/usr/bin/env bash
# status benchmark: phase breakdown, syscall counts, cold/warm, change sizes.
#
# Run as root in WSL (drop_caches + strace).
#   SIZES=100000 bash scripts/status-bench.sh
set -euo pipefail

SIZES=${SIZES:-${1:-"100000"}}
SIZES=${SIZES//,/ }
BIN=${METRO_BIN:-/home/nekomakura/metro-target/release/metro}
ROOT=${BENCH_ROOT:-/home/nekomakura/status-bench}

export METRO_USER_NAME=perf
export METRO_USER_EMAIL=perf@example.com

cold() {
    sync
    echo 3 > /proc/sys/vm/drop_caches
}

# CLOCK_MONOTONIC via perl: WSL's wall clock can step (host suspend / time sync).
now_ns() {
    perl -MTime::HiRes=clock_gettime,CLOCK_MONOTONIC -e 'printf "%.0f\n", clock_gettime(CLOCK_MONOTONIC) * 1e9'
}

timed() {
    local dir=$1 out=$2
    shift 2
    local t0 t1
    t0=$(now_ns)
    ( cd "$dir" && METRO_PROFILE=1 "$@" >/dev/null 2>"$out" )
    t1=$(now_ns)
    echo $(( (t1 - t0) / 1000000 ))
}

wipe() {
    for _ in 1 2 3 4 5; do
        rm -rf "$1" && return 0
        sleep 1
    done
    rm -rf "$1"
}

mkdir -p "$ROOT"

for n in $SIZES; do
    repo="$ROOT/$n/repo"
    out="$ROOT/$n"
    mkdir -p "$out"
    if [ ! -d "$repo/.metro" ]; then
        wipe "$repo"
        mkdir -p "$repo"
        dirs=100
        per=$(( (n + dirs - 1) / dirs ))
        i=0
        while [ "$i" -lt "$n" ]; do
            d=$(( i / per ))
            mkdir -p "$repo/d$d"
            printf 'file %s\n' "$i" > "$repo/d$d/f$i.txt"
            i=$(( i + 1 ))
        done
        ( cd "$repo" && "$BIN" init >/dev/null && "$BIN" add . >/dev/null && "$BIN" commit -m first >/dev/null )
        ( cd "$repo" && "$BIN" gc --pack >/dev/null && "$BIN" gc --prune-packed >/dev/null )
    fi
    # Each run recreates the repository so cold/warm see identical content and
    # mtimes. (`checkout --force` is not used: it fsyncs every file and takes
    # minutes for 100k entries.)
    if [ "${RESET:-0}" = "1" ]; then
        wipe "$repo"
        mkdir -p "$repo"
        dirs=100
        per=$(( (n + dirs - 1) / dirs ))
        i=0
        while [ "$i" -lt "$n" ]; do
            d=$(( i / per ))
            mkdir -p "$repo/d$d"
            printf 'file %s\n' "$i" > "$repo/d$d/f$i.txt"
            i=$(( i + 1 ))
        done
        ( cd "$repo" && "$BIN" init >/dev/null && "$BIN" add . >/dev/null && "$BIN" commit -m first >/dev/null )
        ( cd "$repo" && "$BIN" gc --pack >/dev/null && "$BIN" gc --prune-packed >/dev/null )
    fi

    cold
    cold_ms=$(timed "$repo" "$out/cold.txt" "$BIN" status)
    warm_ms=$(timed "$repo" "$out/warm.txt" "$BIN" status)

    # Baseline: plain recursive walk + stat of the same tree.
    cold
    t0=$(now_ns)
    ( cd "$repo" && find . -path ./.metro -prune -o -type f -print >/dev/null )
    t1=$(now_ns)
    find_cold_ms=$(( (t1 - t0) / 1000000 ))
    t0=$(now_ns)
    ( cd "$repo" && find . -path ./.metro -prune -o -type f -print >/dev/null )
    t1=$(now_ns)
    find_warm_ms=$(( (t1 - t0) / 1000000 ))

    # Syscall counts (strace slows wall time; counts only).
    ( cd "$repo" && strace -c -f -o "$out/strace-cold.txt" "$BIN" status >/dev/null 2>&1 ) || true
    ( cd "$repo" && strace -c -f -o "$out/strace-warm.txt" "$BIN" status >/dev/null 2>&1 ) || true

    # Sparse change: 10 files.
    for i in $(seq 0 9); do printf 'sparse %s\n' "$i" > "$repo/d$((i % 100))/f$i.txt"; done
    sparse_ms=$(timed "$repo" "$out/sparse.txt" "$BIN" status)

    # Dense change: 5000 files.
    for i in $(seq 0 4999); do printf 'dense %s\n' "$i" > "$repo/d$((i % 100))/f$i.txt"; done
    dense_ms=$(timed "$repo" "$out/dense.txt" "$BIN" status)

    echo "RESULT n=$n cold=${cold_ms}ms warm=${warm_ms}ms sparse=${sparse_ms}ms dense=${dense_ms}ms find_cold=${find_cold_ms}ms find_warm=${find_warm_ms}ms"
    echo "{\"n\":$n,\"cold_ms\":$cold_ms,\"warm_ms\":$warm_ms,\"sparse_ms\":$sparse_ms,\"dense_ms\":$dense_ms,\"find_cold_ms\":$find_cold_ms,\"find_warm_ms\":$find_warm_ms}" >> "$ROOT/results.jsonl"
done
