#!/usr/bin/env bash
# Pack build benchmark: worker scaling for `gc --pack` and `gc --compact`.
#
# Run as root in WSL so `drop_caches` works.
#   SIZES=10000,100000 WORKERS=8,1,16,4,2 bash scripts/pack-build-bench.sh
#
# Loose objects are never modified by packing, so the same repository can be
# re-packed for every worker count after deleting `.metro/packs`.
set -euo pipefail

SIZES=${SIZES:-${1:-"10000 100000"}}
SIZES=${SIZES//,/ }
WORKERS=${WORKERS:-${2:-"8 1 16 4 2"}}
WORKERS=${WORKERS//,/ }
BIN=${METRO_BIN:-/home/nekomakura/metro-target/release/metro}
ROOT=${BENCH_ROOT:-/home/nekomakura/pack-build}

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
    cold
    local t0 t1
    t0=$(now_ns)
    ( cd "$dir" && METRO_PROFILE=1 "$@" >/dev/null 2>"$out" )
    t1=$(now_ns)
    echo $(( (t1 - t0) / 1000000 ))
}

mkdir -p "$ROOT"

for n in $SIZES; do
    repo="$ROOT/$n/repo"
    out="$ROOT/$n"
    mkdir -p "$out"
    rm -rf "$repo"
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
    ( cd "$repo" && "$BIN" init >/dev/null )
    ( cd "$repo" && "$BIN" add . >/dev/null )
    ( cd "$repo" && "$BIN" commit -m first >/dev/null )

    for w in $WORKERS; do
        rm -rf "$repo/.metro/packs"
        ms=$(timed "$repo" "$out/w$w.txt" env METRO_PACK_WORKERS="$w" "$BIN" gc --pack)
        objects=$(find "$repo/.metro/packs" -maxdepth 1 -name '*.pack' | wc -l)
        size=$(du -sb "$repo/.metro/packs" | cut -f1)
        echo "PACK n=$n workers=$w wall_ms=$ms packs=$objects bytes=$size"
        echo "{\"n\":$n,\"workers\":$w,\"wall_ms\":$ms,\"packs\":$objects,\"bytes\":$size}" >> "$ROOT/results.jsonl"
    done

    # Compaction: add a second pack (small commit) and merge it back.
    printf 'extra\n' > "$repo/d0/extra.txt"
    ( cd "$repo" && "$BIN" add d0/extra.txt >/dev/null && "$BIN" commit -m second >/dev/null )
    ( cd "$repo" && "$BIN" gc --pack >/dev/null )
    before=$(find "$repo/.metro/packs" -maxdepth 1 -name '*.pack' | wc -l)
    ms=$(timed "$repo" "$out/compact.txt" "$BIN" gc --compact)
    after=$(find "$repo/.metro/packs" -maxdepth 1 -name '*.pack' | wc -l)
    size=$(du -sb "$repo/.metro/packs" | cut -f1)
    echo "COMPACT n=$n before=$before after=$after wall_ms=$ms bytes=$size"
    echo "{\"n\":$n,\"compact\":true,\"packs_before\":$before,\"packs_after\":$after,\"wall_ms\":$ms,\"bytes\":$size}" >> "$ROOT/results.jsonl"
done
