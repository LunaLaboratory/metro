#!/bin/sh
# fsck benchmark: 100k files, cold (as root) / warm, with fsck stats.
#
#   sh scripts/fsck-bench.sh [repo_dir] [files] [runs] [mode]
#
# mode: auto (cold when /proc/sys/vm/drop_caches is writable) | cold | warm
# Writes TSV to stdout: label, wall ms, then the `fsck --json` line.
set -eu

ROOT=${1:-/tmp/metro-fsck-bench}
FILES=${2:-100000}
RUNS=${3:-5}
MODE=${4:-auto}

BIN=${METRO_BIN:-${CARGO_TARGET_DIR:-$HOME/metro-target}/release/metro}
if [ ! -x "$BIN" ]; then
    BIN=target/release/metro
fi

COLD=0
if [ "$MODE" = cold ]; then
    COLD=1
elif [ "$MODE" = auto ] && [ -w /proc/sys/vm/drop_caches ]; then
    COLD=1
fi
cold() {
    if [ "$COLD" = 1 ]; then
        echo 3 > /proc/sys/vm/drop_caches
    fi
}

if [ ! -d "$ROOT/.metro" ]; then
    rm -rf "$ROOT"
    mkdir -p "$ROOT"
    cd "$ROOT"
    "$BIN" init >/dev/null
    dirs=$((FILES / 1000 + 1))
    d=0
    while [ "$d" -lt "$dirs" ]; do
        mkdir -p "d$d"
        d=$((d + 1))
    done
    i=0
    while [ "$i" -lt "$FILES" ]; do
        printf 'file %s\n' "$i" > "d$((i / 1000))/f$i.txt"
        i=$((i + 1))
    done
    "$BIN" add . >/dev/null
    "$BIN" commit -m "bench corpus" >/dev/null
    echo "created $FILES files in $ROOT (cold=$COLD)" >&2
fi

cd "$ROOT"

measure() {
    label=$1
    shift
    sync
    cold
    start=$(date +%s%N)
    out=$("$BIN" "$@" 2>&1)
    end=$(date +%s%N)
    ms=$(((end - start) / 1000000))
    printf '%s\t%s\t%s\n' "$label" "$ms" "$out"
}

phase="warm"
[ "$COLD" = 1 ] && phase="cold"

i=1
while [ "$i" -le "$RUNS" ]; do
    measure "loose-$phase-$i" fsck --all-lines --json
    i=$((i + 1))
done

"$BIN" gc --pack >/dev/null
"$BIN" gc --prune-packed >/dev/null

i=1
while [ "$i" -le "$RUNS" ]; do
    measure "packed-$phase-$i" fsck --all-lines --json
    i=$((i + 1))
done

printf 'size\t%s\t%s\n' "$(du -s "$ROOT/.metro" | cut -f1)" "KiB"
