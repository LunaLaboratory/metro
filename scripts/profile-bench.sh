#!/usr/bin/env bash
set -euo pipefail

N=${1:?file count}
TAG=${2:?tag}
COLD=${3:-1}
ROOT=/home/nekomakura/metro-profile-$TAG
REPO="$ROOT/repo"
OUT="$ROOT/profile"
BIN=/home/nekomakura/metro-target/release/metro

rm -rf "$ROOT"
mkdir -p "$REPO" "$OUT"
cd "$REPO"

DIRS=100
PER_DIR=$(( (N + DIRS - 1) / DIRS ))
i=0
while [ "$i" -lt "$N" ]; do
    d=$(( i / PER_DIR ))
    mkdir -p "d$d"
    printf 'file %s\n' "$i" > "d$d/f$i.txt"
    i=$(( i + 1 ))
done
echo "generated files=$N dirs=$DIRS"

export METRO_USER_NAME=perf
export METRO_USER_EMAIL=perf@example.com

DROP=0
if [ -w /proc/sys/vm/drop_caches ]; then DROP=1; fi
echo "cold_requested=$COLD drop_caches_writable=$DROP"

now_ns() { date +%s%N; }

measure() {
    name=$1; shift
    if [ "$COLD" = "1" ] && [ "$DROP" = "1" ]; then
        sync
        echo 3 > /proc/sys/vm/drop_caches
    fi
    t0=$(now_ns)
    METRO_PROFILE=1 "$@" > /dev/null 2> "$OUT/$name.profile" || true
    t1=$(now_ns)
    ms=$(( (t1 - t0) / 1000000 ))
    echo "TOTAL $name $ms"
}

measure init "$BIN" init
measure add "$BIN" add .
measure commit "$BIN" commit -m "profile $TAG"
measure status "$BIN" status --short
measure readd "$BIN" add .
measure fsck "$BIN" fsck

size=$(du -sb .metro | cut -f1)
objects=$(find .metro/objects -type f | wc -l)
echo "STORAGE bytes=$size objects=$objects"
echo "OUT $OUT"
