#!/usr/bin/env python3
"""Headshot-Exam: a fatal-question gate layered on top of the normal score.

The rule is deliberately separate from the normal pass line:

* 15 or more headshot questions: fail when 1/5 (rounded up) or more fail.
* fewer than 15 headshot questions: fail when 2 or more fail.

A triggered exam fails the whole verification run, not just one spec.
Skipped questions are not counted (they were not asked); only pass/fail
records are considered.
"""

from __future__ import annotations

import argparse
import json
import math
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable

HEADSHOT_BOUNDARY = 15


@dataclass(frozen=True)
class HeadshotVerdict:
    total: int
    failed: int
    allowed_failures: int
    triggered: bool
    rule: str

    def line(self) -> str:
        state = "FAIL" if self.triggered else "PASS"
        return (
            f"Headshot-Exam: {state} "
            f"(failed {self.failed} / {self.total}, allowed {self.allowed_failures}; "
            f"{self.rule})"
        )


def failure_threshold(total: int) -> int:
    """Number of failures that triggers the exam for `total` questions."""
    if total <= 0:
        return 0
    if total >= HEADSHOT_BOUNDARY:
        return max(1, math.ceil(total / 5))
    return 2


def evaluate(records: Iterable) -> HeadshotVerdict:
    """Evaluate records from one spec (CheckRecord or dict-like)."""
    total = 0
    failed = 0
    for record in records:
        if isinstance(record, dict):
            headshot = bool(record.get("headshot"))
            status = record.get("status")
        else:
            headshot = bool(getattr(record, "headshot", False))
            status = getattr(record, "status", None)
        if not headshot or status not in ("pass", "fail"):
            continue
        total += 1
        if status == "fail":
            failed += 1
    threshold = failure_threshold(total)
    triggered = total > 0 and failed >= threshold
    if total >= HEADSHOT_BOUNDARY:
        rule = f">= {HEADSHOT_BOUNDARY}: 1/5 (ceil) = {threshold}"
    elif total > 0:
        rule = f"< {HEADSHOT_BOUNDARY}: 2 failures"
    else:
        rule = "no headshot questions"
    return HeadshotVerdict(
        total=total,
        failed=failed,
        allowed_failures=max(0, threshold - 1) if total > 0 else 0,
        triggered=triggered,
        rule=rule,
    )


def merge(*verdicts: HeadshotVerdict) -> HeadshotVerdict:
    """Aggregate per-spec verdicts into one exam-wide verdict."""
    total = sum(verdict.total for verdict in verdicts)
    failed = sum(verdict.failed for verdict in verdicts)
    threshold = failure_threshold(total)
    triggered = total > 0 and failed >= threshold
    if total >= HEADSHOT_BOUNDARY:
        rule = f">= {HEADSHOT_BOUNDARY}: 1/5 (ceil) = {threshold}"
    elif total > 0:
        rule = f"< {HEADSHOT_BOUNDARY}: 2 failures"
    else:
        rule = "no headshot questions"
    return HeadshotVerdict(
        total=total,
        failed=failed,
        allowed_failures=max(0, threshold - 1) if total > 0 else 0,
        triggered=triggered,
        rule=rule,
    )


def verdict_from_results(path: Path) -> HeadshotVerdict:
    data = json.loads(path.read_text(encoding="utf-8"))
    return evaluate(data.get("checks", []))


def find_results(root: Path) -> list[Path]:
    if root.is_file():
        return [root]
    return sorted(root.glob("*/results.json")) + sorted(root.glob("results.json"))


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        default=None,
        help="directory containing spec result directories (or one results.json)",
    )
    parser.add_argument("--self-test", action="store_true", help="check the rule only")
    args = parser.parse_args(argv)

    if args.self_test:
        cases = [
            (0, 0, False),
            (14, 1, False),
            (14, 2, True),
            (15, 2, False),
            (15, 3, True),
            (20, 3, False),
            (20, 4, True),
            (21, 4, False),
            (21, 5, True),
        ]
        for total, failed, expected in cases:
            triggered = total > 0 and failed >= failure_threshold(total)
            if triggered != expected:
                print(
                    f"self-test failed: total={total} failed={failed} "
                    f"threshold={failure_threshold(total)} expected={expected}",
                    file=sys.stderr,
                )
                return 1
        print("Headshot-Exam self-test: ok")
        return 0

    if not args.root:
        parser.error("--root is required unless --self-test")
    paths = find_results(Path(args.root))
    if not paths:
        print(f"no results.json under {args.root}", file=sys.stderr)
        return 2
    verdicts = []
    for path in paths:
        verdict = verdict_from_results(path)
        verdicts.append(verdict)
        print(f"{path.parent.name}: {verdict.line()}")
    final = merge(*verdicts)
    print(final.line())
    return 1 if final.triggered else 0


if __name__ == "__main__":
    sys.exit(main())
