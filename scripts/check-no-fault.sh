#!/bin/sh
set -eu

# D5: the release CLI must not link the fault-injection hooks.
# Run from projects/software/metro (or set CARGO_TARGET_DIR).
target_dir="${CARGO_TARGET_DIR:-target}"

cargo build --release -p metro-cli --locked

binary="$target_dir/release/metro"
if [ ! -x "$binary" ]; then
    echo "release binary missing: $binary" >&2
    exit 1
fi

for needle in \
    object.before_rename \
    object.after_rename \
    atomic_write.before_rename \
    atomic_write.after_rename \
    atomic_replace.before_rename \
    atomic_replace.after_rename \
    ref.before_replace \
    ref.after_replace \
    index_next.before_write \
    index_next.after_write \
    index.before_apply \
    index.after_apply
do
    if LC_ALL=C grep -aq -- "$needle" "$binary"; then
        echo "fault hook leaked into the release binary: $needle" >&2
        exit 1
    fi
done

echo "release binary has no fault hooks: $binary"
