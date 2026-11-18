#!/bin/sh
# ARM64 release gate (D27).
#
#   sh scripts/cross-check.sh
#
# The normal CI runs on x86_64. Before a release, run this on a machine with the
# Rust 1.80 aarch64 target and the GNU cross compiler installed.
set -eu

cd "$(dirname "$0")/.."

toolchain=$(rustc --version | sed -n 's/^rustc 1\.\([0-9]*\).*/\1/p')
if [ -z "$toolchain" ]; then
    toolchain="unknown"
fi

if ! rustup target list --installed | grep -qx 'aarch64-unknown-linux-gnu'; then
    cat >&2 <<EOF
The active Rust toolchain does not have the aarch64 target.

    rustup target add aarch64-unknown-linux-gnu --toolchain 1.80-x86_64-unknown-linux-gnu

The repository pins Rust 1.80 in rust-toolchain.toml, so the target must be
installed for that toolchain, not only for the default one.
EOF
    exit 127
fi

if ! command -v aarch64-linux-gnu-gcc >/dev/null 2>&1; then
    cat >&2 <<EOF
The aarch64 GNU cross compiler is not installed.

    sudo apt-get install gcc-aarch64-linux-gnu

It is needed for the C dependencies (blake3, zstd) even though this is a
'cargo check'. Install it on the release machine; the normal CI does not
require it.
EOF
    exit 127
fi

export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
export AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar

echo "cross-check: aarch64-unknown-linux-gnu (rustc 1.${toolchain})"
cargo check --target aarch64-unknown-linux-gnu --workspace --all-targets --locked
echo "cross-check: ok"
