#!/usr/bin/env python3
"""CLI wrapper for the Headshot-Exam (implementation in mverify.headshot)."""

from __future__ import annotations

import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from mverify.headshot import main  # noqa: E402

if __name__ == "__main__":
    sys.exit(main())
