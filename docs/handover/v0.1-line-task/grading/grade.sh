#!/bin/sh
# Grade a candidate submission for the v0.2 line-model task.
#
#   sh grade.sh <candidate-src-dir> [output-dir]
#
# <candidate-src-dir> is the directory containing Cargo.toml (the v0.1 tree the
# candidate edited). The script builds it, runs the acceptance suite (its own
# copy), runs the v0.1 regression tests, and writes report.md + grade.json.
#
# No reference implementation is included: only the tests and the rubric.
set -u

GRADER_DIR=$(cd "$(dirname "$0")" && pwd)
CAND=${1:-}
OUT=${2:-"$GRADER_DIR/results"}

if [ -z "$CAND" ] || [ ! -f "$CAND/Cargo.toml" ]; then
    echo "usage: sh grade.sh <candidate-src-dir> [output-dir]" >&2
    exit 2
fi
CAND=$(cd "$CAND" && pwd)
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)

ACCEPTANCE="$GRADER_DIR/acceptance.sh"
CHECKS="$GRADER_DIR/checks.tsv"

log() { echo "$*" | tee -a "$OUT/grade.log"; }
: > "$OUT/grade.log"

# --- build -------------------------------------------------------------------
log "candidate: $CAND"
log "building..."
(cd "$CAND" && cargo build --release --locked -p metro-cli) > "$OUT/build.log" 2>&1
BUILD=$?
# Resolve the binary *after* building (it does not exist before the first run).
BIN="$CAND/target/release/metro"
[ -x "$BIN" ] || BIN="$CAND/target/release/metro.exe"
if [ "$BUILD" -ne 0 ] || [ ! -x "$BIN" ]; then
    log "build: FAILED (see build.log)"
    BUILD=1
else
    log "build: ok ($BIN)"
fi

# --- acceptance --------------------------------------------------------------
rm -rf "$OUT/work"
if [ "$BUILD" -eq 0 ]; then
    METRO_BIN="$BIN" WORK="$OUT/work" sh "$ACCEPTANCE" > "$OUT/acceptance.txt" 2>&1
    ACCEPT_EXIT=$?
else
    echo "skipped: build failed" > "$OUT/acceptance.txt"
    ACCEPT_EXIT=2
fi
OK_COUNT=$(grep -c '^ok: ' "$OUT/acceptance.txt" 2>/dev/null || true)
FAIL_COUNT=$(grep -c '^FAIL: ' "$OUT/acceptance.txt" 2>/dev/null || true)
: "${OK_COUNT:=0}"
: "${FAIL_COUNT:=0}"

# --- per-check results -------------------------------------------------------
# result.tsv: <group> <check> <1|0>
: > "$OUT/result.tsv"
while IFS="	" read -r group name; do
    [ -n "${group:-}" ] || continue
    if grep -Fqx "ok: $name" "$OUT/acceptance.txt" 2>/dev/null; then
        printf '%s\t%s\t1\n' "$group" "$name" >> "$OUT/result.tsv"
    else
        printf '%s\t%s\t0\n' "$group" "$name" >> "$OUT/result.tsv"
    fi
done < "$CHECKS"

# Group totals and passes.
gate_for() {
    # The first check that cannot pass without the feature being implemented.
    case "$1" in
        line) echo "line add feature" ;;
        change) echo "change to feature" ;;
        errors) echo "line rename" ;;
        tag) echo "tag at HEAD" ;;
        close) echo "close current line" ;;
        end) echo "end non-current line" ;;
        line-option) echo "side add via --line" ;;
        *) echo "" ;;
    esac
}

gate_passed() {
    gate=$(gate_for "$1")
    [ -n "$gate" ] || return 0
    grep -Fqx "ok: $gate" "$OUT/acceptance.txt" 2>/dev/null
}

group_score() {
    # group_score <group> <weight>
    g=$1
    w=$2
    if ! gate_passed "$g"; then
        echo "0"
        return
    fi
    total=$(awk -F'\t' -v g="$g" '$1 == g { n++ } END { print n + 0 }' "$OUT/result.tsv")
    pass=$(awk -F'\t' -v g="$g" '$1 == g && $3 == 1 { n++ } END { print n + 0 }' "$OUT/result.tsv")
    if [ "$total" -eq 0 ]; then
        echo "0"
        return
    fi
    # integer rounding: (w * pass + total/2) / total
    echo $(( (w * pass + total / 2) / total ))
}

S_LINE=$(group_score line 15)
S_CHANGE=$(group_score change 20)
S_ERRORS=$(group_score errors 10)
S_TAG=$(group_score tag 10)
S_CLOSE=$(group_score close 10)
S_END=$(group_score end 10)
S_OPT=$(group_score line-option 10)

# --- regression --------------------------------------------------------------
REGRESSION=0
REGRESSION_NOTE="skipped (build failed)"
if [ "$BUILD" -eq 0 ]; then
    (cd "$CAND" && cargo test --workspace --locked) > "$OUT/test-workspace.log" 2>&1
    T1=$?
    (cd "$CAND" && cargo test -p metro-core --features fault --locked) > "$OUT/test-fault.log" 2>&1
    T2=$?
    if [ "$T1" -eq 0 ] && [ "$T2" -eq 0 ]; then
        REGRESSION=15
        REGRESSION_NOTE="cargo test --workspace: ok / --features fault: ok"
    else
        REGRESSION=0
        REGRESSION_NOTE="workspace=$T1 fault=$T2 (see test-*.log)"
    fi
fi

TOTAL=$((S_LINE + S_CHANGE + S_ERRORS + S_TAG + S_CLOSE + S_END + S_OPT + REGRESSION))
[ "$TOTAL" -gt 100 ] && TOTAL=100

# --- report ------------------------------------------------------------------
{
    echo "# grading report"
    echo
    echo "- candidate: \`$CAND\`"
    echo "- date: $(date -u '+%Y-%m-%dT%H:%M:%SZ')"
    echo "- **score: $TOTAL / 100**"
    echo "- acceptance: $OK_COUNT ok / $FAIL_COUNT fail (exit $ACCEPT_EXIT)"
    echo "- regression: $REGRESSION_NOTE"
    echo
    echo "## breakdown"
    echo
    echo "| group | score | max |"
    echo "|---|---:|---:|"
    echo "| line (create/list/show/fork) | $S_LINE | 15 |"
    echo "| change + worktree | $S_CHANGE | 20 |"
    echo "| errors + rename | $S_ERRORS | 10 |"
    echo "| tag | $S_TAG | 10 |"
    echo "| close | $S_CLOSE | 10 |"
    echo "| end | $S_END | 10 |"
    echo "| --line | $S_OPT | 10 |"
    echo "| regression (v0.1 tests + fault) | $REGRESSION | 15 |"
    echo
    echo "## failed checks"
    echo
    awk -F'\t' '$3 == 0 { printf "- %s: %s\n", $1, $2 }' "$OUT/result.tsv"
    echo
    echo "## files"
    echo
    echo "- acceptance.txt / result.tsv / test-*.log / build.log"
} > "$OUT/report.md"

{
    printf '{\n'
    printf '  "candidate": "%s",\n' "$CAND"
    printf '  "score": %s,\n' "$TOTAL"
    printf '  "acceptance_ok": %s,\n' "$OK_COUNT"
    printf '  "acceptance_fail": %s,\n' "$FAIL_COUNT"
    printf '  "groups": {"line": %s, "change": %s, "errors": %s, "tag": %s, "close": %s, "end": %s, "line_option": %s, "regression": %s}\n' \
        "$S_LINE" "$S_CHANGE" "$S_ERRORS" "$S_TAG" "$S_CLOSE" "$S_END" "$S_OPT" "$REGRESSION"
    printf '}\n'
} > "$OUT/grade.json"

log "score: $TOTAL / 100"
log "acceptance: $OK_COUNT ok / $FAIL_COUNT fail"
log "report: $OUT/report.md"
exit 0
