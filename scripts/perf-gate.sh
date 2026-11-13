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
used_dirs=$(( (FILES + per_dir - 1) / per_dir ))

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
v1=$("$BIN" log --oneline | awk '{ print $1 }' | tail -1)
t0=$(now_ns); "$BIN" status --short >/dev/null; t1=$(now_ns); status_ms=$(( (t1 - t0) / 1000000 ))
t0=$(now_ns); "$BIN" fsck >/dev/null; t1=$(now_ns); fsck_ms=$(( (t1 - t0) / 1000000 ))
t0=$(now_ns); "$BIN" add . >/dev/null; t1=$(now_ns); readd_ms=$(( (t1 - t0) / 1000000 ))

# Second revision so that checkout rewrites every tracked file.
i=0
while [ "$i" -lt "$FILES" ]; do
    d=$(( i / per_dir ))
    printf 'v2 file %s\n' "$i" > "d$d/f$i.txt"
    i=$(( i + 1 ))
done
"$BIN" add . >/dev/null
"$BIN" commit -m "perf gate v2" >/dev/null
printf 'keep\n' > keep.txt

t0=$(now_ns)
METRO_PROFILE=1 "$BIN" checkout --force "$v1" >/dev/null 2>"$ROOT/checkout-profile.txt"
t1=$(now_ns)
checkout_ms=$(( (t1 - t0) / 1000000 ))

# Structural counters: checkout must write every file, fsync once per touched
# directory, and fsync exactly one file (the index). A per-file fsync regression
# shows up here as file_fsync > 1.
count_of() {
    awk -v name="$1:" '$2 == name { print $3 }' "$ROOT/checkout-profile.txt" | tail -1
}
worktree_files=$(count_of worktree_files_written)
worktree_dirs=$(count_of worktree_dir_fsync)
file_fsync=$(count_of file_fsync)

fsck_after_exit=0
"$BIN" fsck >/dev/null 2>&1 || fsck_after_exit=$?
untracked_kept=0
[ -f keep.txt ] && untracked_kept=1

# The index written by checkout must carry real stat data: a status right after
# checkout hashes nothing. This guards the C3-E index-quality fix.
METRO_PROFILE=1 "$BIN" status >/dev/null 2>"$ROOT/status-profile.txt"
status_hashes=$(count_of worktree_hashes)

echo "{\"files\":$FILES,\"add_ms\":$add_ms,\"commit_ms\":$commit_ms,\"status_ms\":$status_ms,\"fsck_ms\":$fsck_ms,\"readd_ms\":$readd_ms,\"checkout_ms\":$checkout_ms,\"worktree_files\":${worktree_files:-0},\"worktree_dirs\":${worktree_dirs:-0},\"file_fsync\":${file_fsync:-0},\"status_hashes\":${status_hashes:-0},\"untracked_kept\":$untracked_kept,\"fsck_exit\":$fsck_after_exit}"

# Thresholds are generous and only apply to the smoke dataset (<= 2000 files).
if [ "$FILES" -le 2000 ]; then
    failed=0
    [ "$fsck_after_exit" -eq 0 ] || { echo "gate: fsck failed" >&2; failed=1; }
    [ "$add_ms" -lt 120000 ] || { echo "gate: initial add too slow (${add_ms} ms)" >&2; failed=1; }
    [ "$commit_ms" -lt 3000 ] || { echo "gate: commit too slow (${commit_ms} ms)" >&2; failed=1; }
    [ "$status_ms" -lt 2000 ] || { echo "gate: status too slow (${status_ms} ms)" >&2; failed=1; }
    [ "$fsck_ms" -lt 10000 ] || { echo "gate: fsck too slow (${fsck_ms} ms)" >&2; failed=1; }
    [ "$checkout_ms" -lt 5000 ] || { echo "gate: checkout too slow (${checkout_ms} ms)" >&2; failed=1; }
    [ "${worktree_files:-0}" -eq "$FILES" ] || { echo "gate: checkout wrote ${worktree_files:-0} files, expected $FILES" >&2; failed=1; }
    [ "${worktree_dirs:-0}" -eq "$used_dirs" ] || { echo "gate: checkout fsynced ${worktree_dirs:-0} dirs, expected $used_dirs" >&2; failed=1; }
    [ "${file_fsync:-0}" -eq 1 ] || { echo "gate: checkout performed ${file_fsync:-0} file fsyncs, expected 1 (index only)" >&2; failed=1; }
    [ "${status_hashes:-1}" -eq 0 ] || { echo "gate: status after checkout hashed ${status_hashes:-?} files, expected 0" >&2; failed=1; }
    [ "$untracked_kept" -eq 1 ] || { echo "gate: checkout removed an untracked file" >&2; failed=1; }
    [ "$untracked_kept" -eq 1 ] || { echo "gate: checkout removed an untracked file" >&2; failed=1; }
    exit "$failed"
fi

# For larger datasets report only; the v0.3 targets are tracked separately.
exit "$fsck_after_exit"
