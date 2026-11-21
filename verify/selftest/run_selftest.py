#!/usr/bin/env python3
"""Self-test for the verification suite.

Runs the suite against:

* the reference binary (must score 100),
* a set of mutant shims (each must lose the designated checks),
* optionally a v0.1 binary (must score far below 100).

    python3 verify/selftest/run_selftest.py \
        --bin /path/to/reference/metro \
        --baseline /path/to/v0.1/metro        # optional \
        --out /tmp/verify-selftest
"""

from __future__ import annotations

import argparse
import os
import stat
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
VERIFY = HERE.parent
if str(VERIFY) not in sys.path:
    sys.path.insert(0, str(VERIFY))

from mverify import runner  # noqa: E402
from mverify.report import write as write_report  # noqa: E402

MUTANTS = {
    "tag_traversal": ["tag.traversal.create.exit", "tag.traversal.delete.exit"],
    "close_central": ["safety.close_central.exit"],
    "end_central": ["safety.end_central.exit"],
    "change_no_dirty_check": ["safety.change_dirty.exit"],
    "from_ignored": ["line.add.from.parent"],
    "invalid_name_allowed": ["line.names.add.00-empty.exit"],
    "line_opt_writes_current": ["option.current_unchanged"],
    "checkout_deletes_untracked": ["base.checkout.untracked.kept"],
}


def make_shim(directory: Path, mutant: str, real: Path) -> Path:
    wrapper = directory / f"metro-{mutant}"
    wrapper.write_text(
        "#!/bin/sh\nexport MUTANT=%s\nexport METRO_REAL=%s\nexec python3 %s \"$@\"\n"
        % (mutant, real, HERE / "shim.py"),
        encoding="utf-8",
    )
    wrapper.chmod(wrapper.stat().st_mode | stat.S_IEXEC | stat.S_IXGRP | stat.S_IXOTH)
    return wrapper


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--bin", required=True, help="reference binary")
    parser.add_argument("--baseline", default=None, help="optional v0.1 binary")
    parser.add_argument("--out", required=True)
    parser.add_argument("--spec", default="v0.2-line")
    parser.add_argument("--timeout", type=float, default=30.0)
    args = parser.parse_args()

    spec = runner.load_spec(args.spec)
    reference = Path(args.bin).resolve()
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    os.environ["METRO_REAL"] = str(reference)

    failures: list[str] = []

    # 1. The reference must be clean, otherwise the suite encodes a bug.
    result = runner.run(spec, reference, out / "reference", timeout=args.timeout)
    write_report(result, out / "reference")
    if result.score.total < 99.5:
        failures.append(
            "reference scored %.1f (expected 100): %s"
            % (result.score.total, ", ".join(r.id for r in result.records if r.status == "fail")[:300])
        )
    else:
        print("reference: %.1f / 100" % result.score.total)

    # 2. Every mutant must be caught by its designated checks.
    for mutant, expected in MUTANTS.items():
        shim = make_shim(out, mutant, reference)
        outcome = runner.run(spec, shim, out / f"mutant-{mutant}", timeout=args.timeout)
        write_report(outcome, out / f"mutant-{mutant}")
        failed = {record.id for record in outcome.records if record.status == "fail"}
        missed = [check for check in expected if check not in failed]
        if missed:
            failures.append(
                "mutant %s was not caught (%s); score %.1f"
                % (mutant, ", ".join(missed), outcome.score.total)
            )
        elif outcome.score.total >= 99.99:
            failures.append("mutant %s did not reduce the score" % mutant)
        else:
            print(
                "mutant %-22s caught, score %.1f (critical=%s)"
                % (mutant, outcome.score.total, outcome.score.capped)
            )

    # 3. A v0.1 baseline must lose the line layers.
    if args.baseline:
        baseline = Path(args.baseline).resolve()
        outcome = runner.run(spec, baseline, out / "baseline", timeout=args.timeout)
        write_report(outcome, out / "baseline")
        if outcome.score.total > 60:
            failures.append(
                "v0.1 baseline scored %.1f; expected a large loss" % outcome.score.total
            )
        else:
            print("v0.1 baseline: %.1f / 100" % outcome.score.total)

    if failures:
        print("\nSELFTEST FAILED", file=sys.stderr)
        for failure in failures:
            print(" - " + failure, file=sys.stderr)
        return 1
    print("\nSELFTEST OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
