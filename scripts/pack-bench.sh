#!/usr/bin/env bash
# Pack (D14) benchmark: loose vs packed fsck / commit / storage.
#
# Run as root in WSL so `drop_caches` works.
#   SIZES=10000,100000 bash scripts/pack-bench.sh
#
# For each size:
#   1. build a fresh repo (init / add / commit)
#   2. cold measure: fsck, status, commit
#   3. `gc --pack`, then `gc --prune-packed` (real prune; pack becomes primary)
#   4. cold measure: fsck, status, commit again
#
# Results are appended to $BENCH_ROOT/results.jsonl.
set -euo pipefail

SIZES=${SIZES:-${1:-"10000 100000"}}
SIZES=${SIZES//,/ }
BIN=${METRO_BIN:-/home/nekomakura/metro-target/release/metro}
ROOT=${BENCH_ROOT:-/home/nekomakura/pack-bench}

export METRO_USER_NAME=perf
export METRO_USER_EMAIL=perf@example.com

cold() {
    sync
    echo 3 > /proc/sys/vm/drop_caches
}

# timed <dir> <profile-out> <command...>  -> prints wall ms
#
# WSL's wall clock can step backwards (host suspend / time sync), so elapsed
# time is measured with CLOCK_MONOTONIC via perl. Perl startup adds a few ms;
# reported operations are >= 250 ms.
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

profile_line() {
    # Sum of the named profile slot, in seconds, or 0.
    local file=$1 name=$2
    [ -f "$file" ] || { echo 0; return; }
    awk -v name="$name:" '$2 == name { printf "%.3f", $3 }' "$file" | tail -n1 | grep . || echo 0
}

storage() {
    local repo=$1
    local logical allocated
    logical=$(du -sb "$repo/.metro" | cut -f1)
    allocated=$(du -sh "$repo/.metro" | cut -f1 | tr -d ' ')
    echo "$logical $allocated"
}

mkdir -p "$ROOT"

# A previous run's child process can still be writing while we delete; retry.
wipe() {
    for _ in 1 2 3 4 5; do
        rm -rf "$1" && return 0
        sleep 1
    done
    rm -rf "$1"
}

for n in $SIZES; do
    repo="$ROOT/$n/repo"
    out="$ROOT/$n"
    mkdir -p "$out"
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

    ( cd "$repo" && "$BIN" init >/dev/null )
    ( cd "$repo" && "$BIN" add . >/dev/null )
    ( cd "$repo" && "$BIN" commit -m first >/dev/null )

    loose_fsck=$(timed "$repo" "$out/loose-fsck.txt" "$BIN" fsck)
    loose_status=$(timed "$repo" "$out/loose-status.txt" "$BIN" status)
    printf 'second\n' > "$repo/d0/extra.txt"
    ( cd "$repo" && "$BIN" add d0/extra.txt >/dev/null )
    loose_commit=$(timed "$repo" "$out/loose-commit.txt" "$BIN" commit -m second)
    read logical allocated < <(storage "$repo")

    pack_ms=$(timed "$repo" "$out/pack.txt" "$BIN" gc --pack)
    # Delete the loose duplicates with the real prune phase (pack is primary now).
    prune_ms=$(timed "$repo" "$out/prune.txt" "$BIN" gc --prune-packed)
    loose_left=$(find "$repo/.metro/objects" -mindepth 2 -maxdepth 2 -type f | wc -l)

    packed_fsck=$(timed "$repo" "$out/packed-fsck.txt" "$BIN" fsck)
    packed_status=$(timed "$repo" "$out/packed-status.txt" "$BIN" status)
    printf 'third\n' > "$repo/d0/third.txt"
    ( cd "$repo" && "$BIN" add d0/third.txt >/dev/null )
    packed_commit=$(timed "$repo" "$out/packed-commit.txt" "$BIN" commit -m third)
    read packed_logical packed_allocated < <(storage "$repo")

    packs=$(find "$repo/.metro/packs" -maxdepth 1 -name '*.pack' | wc -l)
    pack_size=$(du -sb "$repo/.metro/packs" | cut -f1)

    echo "RESULT n=$n objects=$n loose_fsck=${loose_fsck}ms packed_fsck=${packed_fsck}ms loose_commit=${loose_commit}ms packed_commit=${packed_commit}ms pack_ms=${pack_ms}ms prune_ms=${prune_ms}ms loose_left=$loose_left loose_allocated=$allocated packed_allocated=$packed_allocated packs=$packs pack_bytes=$pack_size"
    echo "{\"n\":$n,\"loose_fsck_ms\":$loose_fsck,\"packed_fsck_ms\":$packed_fsck,\"loose_status_ms\":$loose_status,\"packed_status_ms\":$packed_status,\"loose_commit_ms\":$loose_commit,\"packed_commit_ms\":$packed_commit,\"pack_ms\":$pack_ms,\"prune_ms\":$prune_ms,\"loose_left\":$loose_left,\"loose_logical\":$logical,\"loose_allocated\":\"$allocated\",\"packed_logical\":$packed_logical,\"packed_allocated\":\"$packed_allocated\",\"packs\":$packs,\"pack_bytes\":$pack_size,\"loose_commit_verify\":\"$(profile_line "$out/loose-commit.txt" 'verify.objects')\",\"packed_commit_verify\":\"$(profile_line "$out/packed-commit.txt" 'verify.objects')\",\"loose_fsck_read\":\"$(profile_line "$out/loose-fsck.txt" 'read.io')\",\"packed_fsck_read\":\"$(profile_line "$out/packed-fsck.txt" 'read.io')\"}" >> "$ROOT/results.jsonl"
done
