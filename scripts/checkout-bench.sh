#!/usr/bin/env bash
# checkout benchmark: 100k-file checkout cost, cold/warm, phase profile.
#
# Run as root in WSL (drop_caches).
#   SIZES=10000 bash scripts/checkout-bench.sh
#
# The repository is prepared with two commits (v1 / v2) that differ in every
# file, so a checkout rewrites the whole worktree.
set -euo pipefail

SIZES=${SIZES:-${1:-"10000 100000"}}
SIZES=${SIZES//,/ }
BIN=${METRO_BIN:-/home/nekomakura/metro-target/release/metro}
ROOT=${BENCH_ROOT:-/home/nekomakura/checkout-bench}

export METRO_USER_NAME=perf
export METRO_USER_EMAIL=perf@example.com

cold() {
    sync
    echo 3 > /proc/sys/vm/drop_caches
}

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

profile_line() {
    local file=$1 name=$2
    [ -f "$file" ] || { echo 0; return; }
    awk -v name="$name:" '$2 == name { printf "%.3f", $3 }' "$file" | tail -n1 | grep . || echo 0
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
            printf 'v1 file %s\n' "$i" > "$repo/d$d/f$i.txt"
            i=$(( i + 1 ))
        done
        ( cd "$repo" && "$BIN" init >/dev/null && "$BIN" add . >/dev/null && "$BIN" commit -m v1 >/dev/null )
        i=0
        while [ "$i" -lt "$n" ]; do
            d=$(( i / per ))
            printf 'v2 file %s\n' "$i" > "$repo/d$d/f$i.txt"
            i=$(( i + 1 ))
        done
        ( cd "$repo" && "$BIN" add . >/dev/null && "$BIN" commit -m v2 >/dev/null )
        ( cd "$repo" && "$BIN" gc --pack >/dev/null && "$BIN" gc --prune-packed >/dev/null )
    fi

    # Four rounds: alternating target commits so every round rewrites the tree.
    # Rounds 1 and 3 drop caches (cold); 2 and 4 keep them (warm).
    # With CHECKOUT_WORKERS set (e.g. "1 2 4 8 16"), run two cold rounds per
    # worker count instead.
    v1=$(cd "$repo" && "$BIN" log --oneline | awk '$2 == "v1" { print $1 }' | tail -1)
    v2=$(cd "$repo" && "$BIN" log --oneline | awk '$2 == "v2" { print $1 }' | tail -1)
    if [ -z "$v1" ] || [ -z "$v2" ]; then
        echo "cannot resolve v1/v2 in $repo" >&2
        exit 1
    fi

    run_round() {
        # run_round <tag> <target> <workers>
        tag=$1
        target=$2
        workers=$3
        cold
        if [ -n "$workers" ]; then
            METRO_CHECKOUT_WORKERS=$workers
            export METRO_CHECKOUT_WORKERS
        fi
        ms=$(timed "$repo" "$out/$tag.txt" "$BIN" checkout --force "$target")
        unset METRO_CHECKOUT_WORKERS 2>/dev/null || true
        fsync=$(profile_line "$out/$tag.txt" write.file_sync)
        dirsync=$(profile_line "$out/$tag.txt" write.dir_sync)
        write=$(profile_line "$out/$tag.txt" write.data)
        read=$(profile_line "$out/$tag.txt" checkout.read)
        pre=$(profile_line "$out/$tag.txt" checkout.preflight)
        path=$(profile_line "$out/$tag.txt" checkout.path)
        dirty=$(profile_line "$out/$tag.txt" checkout.dirty)
        echo "CHECKOUT n=$n tag=$tag workers=${workers:-default} wall_ms=$ms preflight=$pre path=$path dirty=$dirty write=$write file_sync=$fsync dir_sync=$dirsync read=$read"
        echo "{\"n\":$n,\"tag\":\"$tag\",\"workers\":\"${workers:-default}\",\"wall_ms\":$ms,\"preflight_s\":\"$pre\",\"path_s\":\"$path\",\"dirty_s\":\"$dirty\",\"write_s\":\"$write\",\"file_sync_s\":\"$fsync\",\"dir_sync_s\":\"$dirsync\",\"read_s\":\"$read\"}" >> "$ROOT/results.jsonl"
    }

    if [ -n "${CHECKOUT_WORKERS:-}" ]; then
        for w in $CHECKOUT_WORKERS; do
            run_round "w$w-a" "$v1" "$w"
            run_round "w$w-b" "$v2" "$w"
        done
    else
        run_round cold1 "$v1" ""
        run_round warm1 "$v2" ""
        run_round cold2 "$v1" ""
        run_round warm2 "$v2" ""
    fi
done
