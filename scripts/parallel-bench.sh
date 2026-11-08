#!/usr/bin/env bash
# Parallel add benchmark. Run as root in WSL (for drop_caches).
#   bash scripts/parallel-bench.sh [sizes] [workers]
# Default sizes: 10 100 1000 10000 100000
# Default workers: 8 1 16 2 4   (varied order, not monotonic)
set -euo pipefail

SIZES=${SIZES:-${1:-"10 100 1000 10000 100000"}}
WORKERS=${WORKERS:-${2:-"8 1 16 2 4"}}
# Allow comma-separated environment values for shells that dislike spaces.
SIZES=${SIZES//,/ }
WORKERS=${WORKERS//,/ }
BIN=${METRO_BIN:-/home/nekomakura/metro-target/release/metro}
ROOT=${BENCH_ROOT:-/home/nekomakura/parallel-bench}

export METRO_USER_NAME=perf
export METRO_USER_EMAIL=perf@example.com

now_ns() { date +%s%N; }

for n in $SIZES; do
    repo="$ROOT/$n/repo"
    mkdir -p "$ROOT/$n"
    if [ ! -d "$repo" ]; then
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
    fi
    for w in $WORKERS; do
        out="$ROOT/$n/w$w"
        mkdir -p "$out"
        rm -rf "$repo/.metro"
        ( cd "$repo" && "$BIN" init >/dev/null )
        sync
        echo 3 > /proc/sys/vm/drop_caches
        t0=$(now_ns)
        ( cd "$repo" && /usr/bin/time -v env METRO_WORKERS="$w" METRO_PROFILE=1 "$BIN" add . >/dev/null 2>"$out/time.txt" )
        t1=$(now_ns)
        wall_ms=$(( (t1 - t0) / 1000000 ))
        grep -a 'profile' "$out/time.txt" > "$out/profile.txt" || true
        rss=$(grep -a 'Maximum resident' "$out/time.txt" | sed 's/.*: //' || true)
        objects=$(find "$repo/.metro/objects" -type f | wc -l)
        logical=$(du -sb "$repo/.metro" | cut -f1)
        allocated=$(du -sh "$repo/.metro" | cut -f1)
        echo "RESULT n=$n w=$w wall_ms=$wall_ms rss_kb=$rss objects=$objects logical=$logical allocated=$allocated"
        echo "{\"n\":$n,\"workers\":$w,\"wall_ms\":$wall_ms,\"rss_kb\":\"$rss\",\"objects\":$objects,\"logical\":$logical,\"allocated\":\"$allocated\"}" >> "$ROOT/results.jsonl"
    done
done
