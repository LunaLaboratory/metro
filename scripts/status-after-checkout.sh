#!/usr/bin/env bash
# status after checkout: cold/warm, change/delete/untracked, structural counts.
#
# Run as root in WSL (drop_caches). Reuses the repos prepared by
# scripts/checkout-bench.sh (v1 / v2 commits).
#
#   SIZES=100000 bash scripts/status-after-checkout.sh
set -euo pipefail

SIZES=${SIZES:-100000}
SIZES=${SIZES//,/ }
BIN=${METRO_BIN:-/home/nekomakura/metro-target/release/metro}
ROOT=${BENCH_ROOT:-/home/nekomakura/checkout-bench}
OUT=${OUT:-/home/nekomakura/status-after-checkout}

export METRO_USER_NAME=perf
export METRO_USER_EMAIL=perf@example.com

mkdir -p "$OUT"
now() {
    perl -MTime::HiRes=clock_gettime,CLOCK_MONOTONIC \
        -e 'printf "%.0f\n", clock_gettime(CLOCK_MONOTONIC) * 1e9'
}
cold() {
    sync
    echo 3 > /proc/sys/vm/drop_caches
}
count_of() {
    awk -v name="$1:" '$2 == name { print $3 }' "$2" | tail -1
}

measure() {
    # measure <label> <cold|warm> <repo> <outfile>
    label=$1
    mode=$2
    repo=$3
    out=$4
    [ "$mode" = "cold" ] && cold
    t0=$(now)
    ( cd "$repo" && METRO_PROFILE=1 "$BIN" status >/dev/null 2>"$out" )
    t1=$(now)
    ms=$(( (t1 - t0) / 1000000 ))
    stats=$(count_of worktree_stats "$out")
    hashes=$(count_of worktree_hashes "$out")
    echo "STATUS n=$n label=$label wall_ms=$ms stats=${stats:-0} hashes=${hashes:-0}"
    echo "{\"n\":$n,\"label\":\"$label\",\"wall_ms\":$ms,\"stats\":${stats:-0},\"hashes\":${hashes:-0}}" >> "$OUT/results.jsonl"
}

parse_json() {
    # parse_json <repo> -> "staged unstaged_modified unstaged_deleted untracked"
    ( cd "$1" && "$BIN" status --json ) | python3 -c '
import json, sys
d = json.load(sys.stdin)
mod = sum(1 for e in d["unstaged"] if e["status"] == "modified")
dele = sum(1 for e in d["unstaged"] if e["status"] == "deleted")
print(len(d["staged"]), mod, dele, len(d["untracked"]))
'
}

for n in $SIZES; do
    repo="$ROOT/$n/repo"
    if [ ! -d "$repo/.metro" ]; then
        echo "missing repo: $repo (run scripts/checkout-bench.sh first)" >&2
        exit 1
    fi
    v1=$(cd "$repo" && "$BIN" log --oneline | awk '$2 == "v1" { print $1 }' | tail -1)
    v2=$(cd "$repo" && "$BIN" log --oneline | awk '$2 == "v2" { print $1 }' | tail -1)
    if [ -z "$v1" ] || [ -z "$v2" ]; then
        echo "cannot resolve v1/v2 in $repo" >&2
        exit 1
    fi

    # Baseline: fresh checkout, index carries real stat data.
    ( cd "$repo" && "$BIN" checkout --force "$v2" >/dev/null )
    measure "after-checkout" cold "$repo" "$OUT/after-checkout-cold.txt"
    measure "after-checkout" warm "$repo" "$OUT/after-checkout-warm.txt"

    # 10 modified files: only those should be hashed.
    for i in $(seq 0 9); do printf 'modified %s\n' "$i" > "$repo/d0/f$i.txt"; done
    measure "modified-10" warm "$repo" "$OUT/modified.txt"
    read -r _staged mod _del _un < <(parse_json "$repo")
    echo "STATUS-CHECK modified=10 observed_modified=$mod"
    [ "$mod" -eq 10 ] || { echo "expected 10 modified, got $mod" >&2; exit 1; }
    ( cd "$repo" && "$BIN" checkout --force "$v2" >/dev/null )

    # 10 deleted files: detected from the walk, no hashing.
    for i in $(seq 10 19); do rm "$repo/d0/f$i.txt"; done
    measure "deleted-10" warm "$repo" "$OUT/deleted.txt"
    read -r _staged _mod del _un < <(parse_json "$repo")
    echo "STATUS-CHECK deleted=10 observed_deleted=$del"
    [ "$del" -eq 10 ] || { echo "expected 10 deleted, got $del" >&2; exit 1; }
    ( cd "$repo" && "$BIN" checkout --force "$v2" >/dev/null )

    # 10 untracked files: reported without hashing tracked files.
    for i in $(seq 20 29); do printf 'untracked %s\n' "$i" > "$repo/d$i/untracked_$i.txt"; done
    measure "untracked-10" warm "$repo" "$OUT/untracked.txt"
    read -r _staged _mod _del un < <(parse_json "$repo")
    echo "STATUS-CHECK untracked=10 observed_untracked=$un"
    [ "$un" -eq 10 ] || { echo "expected 10 untracked, got $un" >&2; exit 1; }
    for i in $(seq 20 29); do rm "$repo/d$i/untracked_$i.txt"; done

    # commit -> checkout -> status: the index written by checkout must already
    # carry stat data, so the following status hashes nothing.
    printf 'post-checkout commit\n' > "$repo/d0/newfile.txt"
    ( cd "$repo" && "$BIN" add d0/newfile.txt >/dev/null && "$BIN" commit -m post >/dev/null )
    v3=$(cd "$repo" && "$BIN" log --oneline | head -1 | awk '{ print $1 }')
    ( cd "$repo" && "$BIN" checkout --force "$v3" >/dev/null )
    measure "commit-checkout-status" warm "$repo" "$OUT/after-commit-checkout.txt"
done
