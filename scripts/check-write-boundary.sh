#!/bin/sh
# V4 write-boundary check. See scripts/check-write-boundary.py.
set -eu
cd "$(dirname "$0")/.."
python3 scripts/check-write-boundary.py "$@"
