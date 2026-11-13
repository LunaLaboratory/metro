#!/bin/sh
# Black-box acceptance tests for the v0.2 line model.
#
#   METRO_BIN=/path/to/metro sh acceptance.sh
#
# Only the public CLI is used. Each test prints "ok: <name>" or "FAIL: <name>";
# the script exits non-zero if any test failed.
set -u

BIN=${METRO_BIN:-}
if [ -z "$BIN" ] || [ ! -x "$BIN" ]; then
    echo "METRO_BIN must point to an executable metro binary" >&2
    exit 2
fi

ROOT=${WORK:-$(pwd)/acceptance-work}
rm -rf "$ROOT"
mkdir -p "$ROOT"
cd "$ROOT"

export METRO_USER_NAME=accept
export METRO_USER_EMAIL=accept@example.com
unset METRO_LINE 2>/dev/null || true

FAILED=0
fail() { echo "FAIL: $*"; FAILED=$((FAILED + 1)); }
ok() { echo "ok: $*"; }
check() {
    name=$1
    shift
    if "$@" >/dev/null 2>&1; then ok "$name"; else fail "$name"; fi
}
check_fail() {
    name=$1
    shift
    if "$@" >/dev/null 2>&1; then fail "$name (expected non-zero exit)"; else ok "$name"; fi
}
expect_file() {
    if [ ! -f "$1" ]; then
        fail "missing file $1"
        return
    fi
    if [ "$(cat "$1")" = "$2" ]; then
        ok "file $1 content"
    else
        fail "$1 content: expected [$2], got [$(cat "$1")]"
    fi
}
contains() {
    case "$2" in
        *"$3"*) ok "$1" ;;
        *) fail "$1 (output does not contain '$3')" ;;
    esac
}
not_contains() {
    case "$2" in
        *"$3"*) fail "$1 (output unexpectedly contains '$3')" ;;
        *) ok "$1" ;;
    esac
}
empty() {
    [ -z "$2" ] && ok "$1" || fail "$1 (expected empty output, got [$2])"
}

# --- setup -------------------------------------------------------------------
mkdir repo
cd repo
check "init" "$BIN" init

printf 'central-1\n' > a.txt
check "central add" "$BIN" add a.txt
check "central commit" "$BIN" commit -m central-1

# --- 1. line add forks from the current head ---------------------------------
check "line add feature" "$BIN" line add feature
listing=$("$BIN" line list 2>&1)
contains "line list shows feature" "$listing" "feature"
contains "line list marks current" "$listing" "* central"
asked=$("$BIN" line show feature 2>&1)
contains "line show works" "$asked" "feature"
forklog=$("$BIN" --line feature log --oneline 2>&1)
contains "new line forks from current head" "$forklog" "central-1"

# --- 2. change switches the line and the worktree ----------------------------
check "change to feature" "$BIN" change feature
current=$(cat .metro/current 2>/dev/null || true)
[ -n "$current" ] && ok ".metro/current written" || fail ".metro/current missing"

printf 'feature-1\n' > b.txt
check "feature add" "$BIN" add b.txt
check "feature commit" "$BIN" commit -m feature-1
feature_log=$("$BIN" log --oneline 2>&1)
contains "feature has its own commit" "$feature_log" "feature-1"
contains "feature keeps the fork point" "$feature_log" "central-1"

# --- 3. switching back restores central's tree -------------------------------
check "change back to central" "$BIN" change central
expect_file a.txt "central-1"
[ ! -f b.txt ] || fail "b.txt (feature-only) should be removed by change"
central_log=$("$BIN" --line central log --oneline 2>&1)
contains "central has its own commit" "$central_log" "central-1"
not_contains "central log excludes feature" "$central_log" "feature-1"
empty "central status clean" "$("$BIN" status --short 2>&1)"

# --- 4. unknown line is rejected ---------------------------------------------
check_fail "change unknown line" "$BIN" change no-such-line
check_fail "line show unknown" "$BIN" line show no-such-line

# --- 5. rename ----------------------------------------------------------------
check "line rename" "$BIN" line rename feature feature-renamed
list2=$("$BIN" line list 2>&1)
contains "renamed line is listed" "$list2" "feature-renamed"
check_fail "old name is gone" "$BIN" line show feature

# --- 6. tags ------------------------------------------------------------------
check "tag at HEAD" "$BIN" tag release-1
tag_list=$("$BIN" tag 2>&1)
contains "tag list shows tag" "$tag_list" "release-1"
check_fail "duplicate tag rejected" "$BIN" tag release-1
check "tag delete" "$BIN" tag -d release-1
empty "tag list empty after delete" "$("$BIN" tag 2>&1)"

# --- 7. close: checkout stays possible, add/commit are refused --------------
check "line add closedline" "$BIN" line add closedline
check "change to closedline" "$BIN" change closedline
printf 'closed-line-work\n' > a.txt
check "add before close" "$BIN" add a.txt
check "close current line" "$BIN" close closedline
check_fail "commit on closed line" "$BIN" commit -m should-fail
printf 'late\n' > late.txt
check_fail "add after close" "$BIN" add late.txt
check "change away from closed line" "$BIN" change central --force
closed_list=$("$BIN" line list 2>&1)
not_contains "line list hides closed line" "$closed_list" "closedline"
all_list=$("$BIN" line list --all 2>&1)
contains "line list --all shows closed line" "$all_list" "closedline"
check "change to closed line is allowed" "$BIN" change closedline
check_fail "commit on closed line after re-change" "$BIN" commit -m still-closed
check "change back" "$BIN" change central --force
check "fsck after close" "$BIN" fsck

# --- 8. end: current line is refused, then the line disappears ---------------
check "change to closedline again" "$BIN" change closedline
check_fail "end current line" "$BIN" end closedline --reason done
check "change away" "$BIN" change central --force
check "end non-current line" "$BIN" end closedline --reason done
all_after=$("$BIN" line list --all 2>&1)
not_contains "ended line is gone from --all" "$all_after" "closedline"
check_fail "ended line show" "$BIN" line show closedline
check "fsck after end" "$BIN" fsck

# --- 9. --line isolates commands without touching .metro/current -------------
before=$(cat .metro/current)
check "line add side" "$BIN" line add side
printf 'side-1\n' > e.txt
check "side add via --line" "$BIN" --line side add e.txt
check "side commit via --line" "$BIN" --line side commit -m side-1
after=$(cat .metro/current)
[ "$before" = "$after" ] && ok "--line does not change current" || fail "--line changed .metro/current"
side_log=$("$BIN" --line side log --oneline 2>&1)
contains "side has its commit" "$side_log" "side-1"
central_now=$("$BIN" --line central log --oneline 2>&1)
not_contains "central does not see side" "$central_now" "side-1"

# --- 10. central is still usable and healthy ---------------------------------
printf 'central-2\n' > c.txt
check "central add 2" "$BIN" add c.txt
check "central commit 2" "$BIN" commit -m central-2
check "fsck final" "$BIN" fsck

echo
if [ "$FAILED" -ne 0 ]; then
    echo "acceptance: $FAILED test(s) failed"
    exit 1
fi
echo "acceptance: all tests passed"
