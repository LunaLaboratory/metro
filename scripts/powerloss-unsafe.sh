#!/bin/sh
# Unsafe durability x power-loss matrix (opt-in).
#
# The VM itself is external to the repository (see docs/VM-POWERLOSS.md).
# Set METRO_POWERLOSS_RUNNER to a command that boots the VM, runs the unsafe
# workload, kills power, and boots again. This script runs it N times and
# verifies the repository with fsck.
#
#   METRO_POWERLOSS_RUNNER=/path/to/qemu_cycle.sh \
#   METRO_POWERLOSS_REPO=/path/to/repo \
#   sh scripts/powerloss-unsafe.sh 10
set -eu

ROUNDS=${1:-10}
RUNNER=${METRO_POWERLOSS_RUNNER:-}
REPO=${METRO_POWERLOSS_REPO:-}
BIN=${METRO_BIN:-"${CARGO_TARGET_DIR:-target}/release/metro"}

if [ -z "$RUNNER" ] || [ ! -x "$RUNNER" ]; then
    cat >&2 <<EOF
powerloss-unsafe: METRO_POWERLOSS_RUNNER is not set or not executable.

The QEMU workflow lives outside this repository (docs/VM-POWERLOSS.md).
Point it at a runner that boots the VM, runs the unsafe workload, cuts power,
and boots again. Example:

    METRO_POWERLOSS_RUNNER=/path/to/qemu_powerloss_unsafe.sh \\
    METRO_POWERLOSS_REPO=/path/to/repo \\
    sh scripts/powerloss-unsafe.sh 10
EOF
    exit 2
fi
if [ -z "$REPO" ] || [ ! -d "$REPO/.metro" ]; then
    echo "powerloss-unsafe: METRO_POWERLOSS_REPO must be an initialized repository" >&2
    exit 2
fi
if [ ! -x "$BIN" ]; then
    echo "powerloss-unsafe: metro binary not found: $BIN" >&2
    exit 2
fi

round=1
while [ "$round" -le "$ROUNDS" ]; do
    echo "powerloss round $round/$ROUNDS"
    METRO_DURABILITY=unsafe "$RUNNER"
    ( cd "$REPO" && "$BIN" fsck --all-lines >/dev/null )
    round=$((round + 1))
done

echo "powerloss-unsafe: $ROUNDS rounds ok"
