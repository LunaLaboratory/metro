#!/usr/bin/env python3
"""Run metro verification specs.

    python3 verify/run.py list  --spec v0.2-line
    python3 verify/run.py run   --spec v0.2-line --bin target/release/metro --out out/
    python3 verify/run.py kit   --spec v0.2-line --out dist/v0.2-line-tests

The harness uses only the public CLI, so it grades any implementation.
"""

from __future__ import annotations

import argparse
import hashlib
import shutil
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from mverify import runner  # noqa: E402
from mverify.headshot import evaluate as headshot_evaluate  # noqa: E402
from mverify.report import write as write_report  # noqa: E402


def cmd_list(args: argparse.Namespace) -> int:
    spec = runner.load_spec(args.spec)
    total = sum(item.weight for item in spec.scenarios)
    print(f"spec: {spec.name} {spec.version} — {spec.description}")
    print(f"scenarios: {len(spec.scenarios)}  weight: {total:g}")
    print()
    print(f"{'scenario':32} {'layer':5} {'weight':>6}  description")
    for item in spec.scenarios:
        print(f"{item.id:32} {item.layer:5} {item.weight:>6g}  {item.description}")
    return 0


def cmd_run(args: argparse.Namespace) -> int:
    spec = runner.load_spec(args.spec)
    binary = Path(args.bin).resolve()
    if not binary.is_file():
        print(f"binary not found: {binary}", file=sys.stderr)
        return 2
    outcome = runner.run(
        spec,
        binary,
        Path(args.out),
        only=args.only,
        timeout=args.timeout,
    )
    report = write_report(outcome, Path(args.out))
    result = outcome.score
    print(
        f"{outcome.spec.name}: {result.total:.1f} / {outcome.spec.max_score:g} "
        f"({sum(1 for r in outcome.records if r.status == 'pass')} passed, "
        f"{sum(1 for r in outcome.records if r.status == 'fail')} failed, "
        f"{sum(1 for r in outcome.records if r.status == 'skip')} skipped) "
        f"in {outcome.duration_ms / 1000:.1f}s"
    )
    print(f"report: {report}")
    if result.capped:
        print(
            f"critical violation: capped at {spec.max_score * 0.55:g} "
            f"({len(result.critical_failures)} checks)"
        )
    if spec.pass_line is not None:
        print(
            f"pass line: {spec.pass_line:g} — "
            f"{'PASS' if result.total >= spec.pass_line and not result.capped else 'FAIL'}"
        )
    headshot = headshot_evaluate(outcome.records)
    print(headshot.line())
    if headshot.triggered:
        return 1
    if args.require_l4:
        l4 = [record for record in outcome.records if record.layer == "L4"]
        if l4 and all(record.status == "skip" for record in l4):
            print(
                "required L4 layer was skipped (install strace or unset --require-l4)",
                file=sys.stderr,
            )
            return 1
    if args.strict and (result.total < spec.max_score or result.capped):
        return 1
    if args.fail_under is not None and result.total < args.fail_under:
        return 1
    return 0


def cmd_kit(args: argparse.Namespace) -> int:
    spec = runner.load_spec(args.spec)
    destination = Path(args.out)
    if destination.exists():
        if not args.force:
            print(f"{destination} exists (use --force to replace)", file=sys.stderr)
            return 2
        shutil.rmtree(destination)
    destination.mkdir(parents=True)
    shutil.copytree(HERE / "mverify", destination / "mverify")
    (destination / "specs").mkdir()
    (destination / "specs" / "__init__.py").write_text("", encoding="utf-8")
    module = runner.SPEC_MODULES[args.spec]
    shutil.copy2(HERE / f"{module.replace('.', '/')}.py", destination / "specs" / f"{module.split('.')[-1]}.py")
    shutil.copy2(HERE / "run.py", destination / "run.py")
    version = f"{spec.name} {spec.version} kit 1\n"
    (destination / "VERSION").write_text(version, encoding="utf-8")
    fail_under = f" --fail-under {spec.pass_line:g}" if spec.pass_line is not None else ""
    grade = f"""#!/bin/sh
# Grade a candidate binary with the {spec.name} suite.
#
#   sh grade.sh /path/to/metro [output-dir]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin=${{1:-}}
out=${{2:-${{TMPDIR:-/tmp}}/metro-results}}
if [ -z "$bin" ] || [ ! -x "$bin" ]; then
    echo "usage: sh grade.sh <path-to-metro-binary> [output-dir]" >&2
    exit 2
fi
exec python3 "$here/run.py" run --spec "{args.spec}" --bin "$bin" --out "$out"{fail_under}
"""
    (destination / "grade.sh").write_text(grade, encoding="utf-8")
    (destination / "grade.sh").chmod(0o755)
    manifest = []
    for path in sorted(destination.rglob("*")):
        if path.is_file():
            digest = hashlib.sha256(path.read_bytes()).hexdigest()
            manifest.append(f"{digest}  {path.relative_to(destination).as_posix()}")
    (destination / "MANIFEST.sha256").write_text("\n".join(manifest) + "\n", encoding="utf-8")
    print(f"kit written to {destination} ({len(manifest)} files)")
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--spec", default="v0.2-line", help="spec name (default: v0.2-line)")
    common = argparse.ArgumentParser(add_help=False)
    common.add_argument(
        "--spec",
        default=argparse.SUPPRESS,
        help="spec name (also accepted after the subcommand)",
    )
    sub = parser.add_subparsers(dest="command", required=True)

    listing = sub.add_parser("list", parents=[common], help="show scenarios and weights")
    listing.set_defaults(func=cmd_list)

    run_parser = sub.add_parser("run", parents=[common], help="run a spec against a binary")
    run_parser.add_argument("--bin", required=True, help="path to the metro binary")
    run_parser.add_argument("--out", required=True, help="output directory")
    run_parser.add_argument("--only", default=None, help="run scenarios whose id/group contains this")
    run_parser.add_argument("--timeout", type=float, default=30.0, help="per-command timeout (s)")
    run_parser.add_argument("--fail-under", type=float, default=None, help="exit 1 below this score")
    run_parser.add_argument(
        "--require-l4",
        action="store_true",
        help="exit 1 when the spec has an L4 layer but every L4 check was skipped",
    )
    run_parser.add_argument(
        "--strict",
        action="store_true",
        help="exit 1 unless every automated point is earned",
    )
    run_parser.set_defaults(func=cmd_run)

    kit = sub.add_parser("kit", parents=[common], help="assemble a candidate test kit")
    kit.add_argument("--out", required=True)
    kit.add_argument("--force", action="store_true")
    kit.set_defaults(func=cmd_kit)

    args = parser.parse_args(argv)
    return args.func(args)


if __name__ == "__main__":
    raise SystemExit(main())
