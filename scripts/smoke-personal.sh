#!/bin/sh
# Personal-development smoke test: a handful of add/commit/checkout cycles run
# one command at a time, the way a single developer would use metro.
#
#   sh scripts/smoke-personal.sh
#
# Run from projects/software/metro after `cargo build --release -p metro-cli`.
set -eu

BIN=${METRO_BIN:-${CARGO_TARGET_DIR:-target}/release/metro}
ROOT=${SMOKE_ROOT:-${TMPDIR:-/tmp}/metro-smoke-personal}
rm -rf "$ROOT"
mkdir -p "$ROOT/repo"
cd "$ROOT/repo"

export METRO_USER_NAME=smoke
export METRO_USER_EMAIL=smoke@example.com

fail() {
    echo "smoke: FAIL: $*" >&2
    exit 1
}

expect_eq() {
    [ "$1" = "$2" ] || fail "expected [$2], got [$1] ($3)"
}

expect_file() {
    [ -f "$1" ] || fail "missing file $1"
    expect_eq "$(cat "$1")" "$2" "content of $1"
}

"$BIN" init >/dev/null
expect_eq "$("$BIN" status --short | wc -l | tr -d ' ')" "0" "empty status"

printf 'hello\n' > a.txt
"$BIN" add a.txt >/dev/null
"$BIN" commit -m "first" >/dev/null

printf 'world\n' > b.txt
"$BIN" add b.txt >/dev/null
"$BIN" commit -m "second" >/dev/null

printf 'hello again\n' > a.txt
"$BIN" add a.txt >/dev/null
"$BIN" commit -m "third" >/dev/null

count=$("$BIN" log --oneline | wc -l | tr -d ' ')
expect_eq "$count" "3" "log length"
first=$("$BIN" log --oneline | awk '{ print $1 }' | tail -1)

expect_eq "$("$BIN" status --short | wc -l | tr -d ' ')" "0" "clean status"
expect_eq "$("$BIN" show "$first" | grep -c 'first')" "1" "show first commit"

# Checkout an older revision, then come back to HEAD.
"$BIN" checkout --force "$first" >/dev/null
expect_file a.txt "hello"
[ ! -f b.txt ] || fail "b.txt should not exist at the first commit"
"$BIN" checkout --force "@" >/dev/null

expect_file a.txt "hello again"
expect_file b.txt "world"
expect_eq "$("$BIN" status --short | wc -l | tr -d ' ')" "0" "status after round trip"
"$BIN" fsck >/dev/null

# An untracked file must survive checkout.
printf 'keep me\n' > keep.txt
"$BIN" checkout --force "$first" >/dev/null
expect_file keep.txt "keep me"
"$BIN" checkout --force "@" >/dev/null
expect_file keep.txt "keep me"
expect_eq "$("$BIN" status --short | wc -l | tr -d ' ')" "1" "only keep.txt untracked"

# Pack the loose objects, drop the duplicates, merge packs, and read again.
"$BIN" gc --pack >/dev/null
"$BIN" gc --prune-packed >/dev/null
"$BIN" gc --compact >/dev/null
"$BIN" fsck >/dev/null
expect_eq "$("$BIN" log --oneline | wc -l | tr -d ' ')" "3" "log after gc"
expect_file a.txt "hello again"
expect_file b.txt "world"

# A new commit after the pack became the primary read path.
printf 'after gc\n' > c.txt
"$BIN" add c.txt >/dev/null
"$BIN" commit -m "after gc" >/dev/null
expect_eq "$("$BIN" log --oneline | wc -l | tr -d ' ')" "4" "log after commit"
"$BIN" fsck >/dev/null
expect_eq "$("$BIN" status --short | wc -l | tr -d ' ')" "1" "only keep.txt untracked"

echo "smoke: OK (4 commits, checkout round trip, pack/prune/compact, fsck clean)"
