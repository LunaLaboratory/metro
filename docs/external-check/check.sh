#!/bin/sh
# metro external check — runs on the target device and writes results/.
#
#   METRO_BIN=/path/to/metro sh check.sh
#   FILES=500 sh check.sh
set -u

BIN=${METRO_BIN:-}
if [ -z "$BIN" ] || [ ! -x "$BIN" ]; then
    echo "METRO_BIN must point to an executable metro binary" >&2
    exit 2
fi

FILES=${FILES:-2000}
DIRS=${DIRS:-20}
WORK=${WORK:-./work}
RESULTS=${RESULTS:-./results}
# Make them absolute: the script changes directories later.
case "$WORK" in /*) ;; *) WORK=$(pwd)/$WORK ;; esac
case "$RESULTS" in /*) ;; *) RESULTS=$(pwd)/$RESULTS ;; esac
export METRO_USER_NAME=external
export METRO_USER_EMAIL=external@example.com

rm -rf "$WORK" "$RESULTS"
mkdir -p "$WORK/repo" "$RESULTS"
cd "$WORK/repo"

FAILURES="$RESULTS/failures.log"
: > "$FAILURES"
OK=1

fail() {
    echo "FAIL: $*" >> "$FAILURES"
    OK=0
}

# --- portable monotonic clock -------------------------------------------------
if command -v perl >/dev/null 2>&1; then
    now_ms() {
        perl -MTime::HiRes=clock_gettime,CLOCK_MONOTONIC -e 'printf "%.0f\n", clock_gettime(CLOCK_MONOTONIC) * 1000'
    }
elif command -v python3 >/dev/null 2>&1; then
    now_ms() { python3 -c 'import time; print(int(time.monotonic()*1000))'; }
else
    now_ms() { echo $(( $(date +%s) * 1000 )); }
fi

RESULTS_JSON="$RESULTS/results.json"
: > "$RESULTS_JSON"
TIMES=""
record() {
    # record <name> <ms> <exit>
    printf '{"name":"%s","ms":%s,"exit":%s}\n' "$1" "$2" "$3" >> "$RESULTS_JSON"
    TIMES="$TIMES $1=${2}ms"
    [ "$3" -eq 0 ] || fail "$1 exited $3"
}

run() {
    # run <name> <command...>
    name=$1
    shift
    t0=$(now_ms)
    "$@" >/dev/null 2>&1
    code=$?
    t1=$(now_ms)
    record "$name" "$((t1 - t0))" "$code"
    return $code
}

expect_eq() {
    [ "$1" = "$2" ] || fail "expected [$2], got [$1] ($3)"
}

expect_file() {
    [ -f "$1" ] || { fail "missing $1"; return; }
    expect_eq "$(cat "$1")" "$2" "content of $1"
}

# --- small workflow -----------------------------------------------------------
run init "$BIN" init

printf 'hello\n' > a.txt
run add-a "$BIN" add a.txt
run commit-1 "$BIN" commit -m first

printf 'world\n' > b.txt
run add-b "$BIN" add b.txt
run commit-2 "$BIN" commit -m second

printf 'hello again\n' > a.txt
run add-a2 "$BIN" add a.txt
run commit-3 "$BIN" commit -m third

expect_eq "$("$BIN" log --oneline | wc -l | tr -d ' ')" "3" "log length"
first=$("$BIN" log --oneline | awk '{ print $1 }' | tail -1)
run show "$BIN" show "$first"
run diff "$BIN" diff "$first" "@"
expect_eq "$("$BIN" status --short | wc -l | tr -d ' ')" "0" "clean status"

printf 'keep me\n' > keep.txt
run checkout-first "$BIN" checkout --force "$first"
expect_file a.txt "hello"
[ -f b.txt ] && fail "b.txt should not exist at the first commit"
expect_file keep.txt "keep me"

run checkout-head "$BIN" checkout --force "@"
expect_file a.txt "hello again"
expect_file b.txt "world"
expect_file keep.txt "keep me"
run fsck-1 "$BIN" fsck

run pack "$BIN" gc --pack
run prune "$BIN" gc --prune-packed
run compact "$BIN" gc --compact
run fsck-2 "$BIN" fsck
run log-after-gc "$BIN" log --oneline
run show-after-gc "$BIN" show "$first"
run checkout-after-gc "$BIN" checkout --force "$first"
run checkout-head2 "$BIN" checkout --force "@"
expect_file a.txt "hello again"

printf 'after gc\n' > c.txt
run add-c "$BIN" add c.txt
run commit-4 "$BIN" commit -m "after gc"
run fsck-3 "$BIN" fsck

# --- larger dataset -----------------------------------------------------------
rm -rf "$WORK/big"
mkdir -p "$WORK/big"
cd "$WORK/big"
run init-big "$BIN" init

per_dir=$(( (FILES + DIRS - 1) / DIRS ))
i=0
while [ "$i" -lt "$FILES" ]; do
    d=$(( i / per_dir ))
    mkdir -p "d$d"
    printf 'file %s\n' "$i" > "d$d/f$i.txt"
    i=$(( i + 1 ))
done
run add-big "$BIN" add .
run commit-big "$BIN" commit -m v1
v1=$("$BIN" log --oneline | awk '{ print $1 }' | tail -1)
run status-big "$BIN" status --short
run fsck-big "$BIN" fsck

i=0
while [ "$i" -lt "$FILES" ]; do
    d=$(( i / per_dir ))
    printf 'v2 file %s\n' "$i" > "d$d/f$i.txt"
    i=$(( i + 1 ))
done
run add-big2 "$BIN" add .
run commit-big2 "$BIN" commit -m v2
printf 'keep\n' > keep.txt

t0=$(now_ms)
METRO_PROFILE=1 "$BIN" checkout --force "$v1" >/dev/null 2>"$RESULTS/profile-checkout.txt"
code=$?
t1=$(now_ms)
record checkout-big "$((t1 - t0))" "$code"

count_of() {
    awk -v name="$1:" '$2 == name { print $3 }' "$RESULTS/profile-checkout.txt" | tail -1
}
worktree_files=$(count_of worktree_files_written)
worktree_dirs=$(count_of worktree_dir_fsync)
file_fsync=$(count_of file_fsync)
used_dirs=$(( (FILES + per_dir - 1) / per_dir ))

[ "${worktree_files:-0}" -eq "$FILES" ] || fail "checkout wrote ${worktree_files:-0} files, expected $FILES"
[ "${worktree_dirs:-0}" -eq "$used_dirs" ] || fail "checkout fsynced ${worktree_dirs:-0} dirs, expected $used_dirs"
[ "${file_fsync:-0}" -eq 1 ] || fail "checkout performed ${file_fsync:-0} file fsyncs, expected 1 (index only)"
[ -f keep.txt ] || fail "checkout removed an untracked file"

# checkout does not move HEAD, so the index (v1) differs from HEAD (v2) and the
# tracked files legitimately show as staged. Only untracked entries matter here.
untracked_count=$("$BIN" status --short | awk '/^\?\?/ { count++ } END { print count + 0 }')
expect_eq "$untracked_count" "1" "only keep.txt untracked"
run fsck-big-after "$BIN" fsck

# --- report -------------------------------------------------------------------
{
    echo "# metro external check"
    echo
    echo "- date: $(date -u '+%Y-%m-%dT%H:%M:%SZ')"
    echo "- commit: $(cat "$RESULTS/../VERSION" 2>/dev/null || echo unknown)"
    echo "- files: $FILES (dirs: $DIRS)"
    echo "- ok: $OK"
    echo
    echo "## environment"
    echo
    echo '```'
    uname -a 2>/dev/null || true
    echo "nproc: $(nproc 2>/dev/null || echo unknown)"
    command -v free >/dev/null 2>&1 && free -h 2>/dev/null || true
    df -T . 2>/dev/null || df -h . 2>/dev/null || true
    "$BIN" --version 2>/dev/null || true
    echo '```'
    echo
    echo "## times"
    echo
    echo '```'
    for entry in $TIMES; do echo "$entry"; done
    echo '```'
    echo
    echo "## checkout structure"
    echo
    echo '```'
    echo "worktree_files_written: ${worktree_files:-0}"
    echo "worktree_dir_fsync: ${worktree_dirs:-0}"
    echo "file_fsync: ${file_fsync:-0}"
    echo '```'
} > "$RESULTS/report.md"

if [ -s "$FAILURES" ]; then
    echo "check: FAILED (see results/failures.log)"
    cat "$FAILURES" >&2
    exit 1
fi

echo "check: OK ($FILES files)$TIMES"
exit 0
