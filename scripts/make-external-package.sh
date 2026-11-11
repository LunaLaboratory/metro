#!/bin/sh
# Build the external-check package (procedure + scripts only).
#
#   sh scripts/make-external-package.sh [output-dir]
#
# Output: <output-dir>/metro-external-check-<commit>.tar.gz
# Default output-dir: .local/temp (gitignored; at the repository root, not here)
set -eu

HERE=$(cd "$(dirname "$0")" && pwd)
METRO=$(cd "$HERE/.." && pwd)
REPO=$(cd "$METRO/../../.." && pwd)
OUT=${1:-$REPO/.local/temp}

# The worktree may be checked out with Windows-style `.git` paths that WSL
# cannot resolve, so allow the caller to pass the commit explicitly.
COMMIT=${COMMIT:-$(git -c safe.directory='*' -C "$REPO" rev-parse --short HEAD 2>/dev/null || echo unknown)}
NAME="metro-external-check-$COMMIT"
STAGE=$(mktemp -d)
PKG="$STAGE/$NAME"
mkdir -p "$PKG"

cp "$METRO/docs/external-check/README.md" "$PKG/README.md"
cp "$METRO/docs/external-check/AGENT.md" "$PKG/AGENT.md"
cp "$METRO/docs/external-check/expected.md" "$PKG/expected.md"
cp "$METRO/docs/external-check/check.sh" "$PKG/check.sh"
cp "$METRO/docs/EXTERNAL-CHECK.md" "$PKG/PROCEDURE.md"
chmod +x "$PKG/check.sh"
echo "$COMMIT" > "$PKG/VERSION"

mkdir -p "$OUT"
tar -C "$STAGE" -czf "$OUT/$NAME.tar.gz" "$NAME"
rm -rf "$STAGE"
echo "$OUT/$NAME.tar.gz"
