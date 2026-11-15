#!/usr/bin/env python3
"""Compare the newest nightly benchmark run with the recent history.

    python3 scripts/bench-compare.py --history DIR [--threshold 20] [--fail]

History layout (written by scripts/nightly-bench.sh):

    DIR/<UTC timestamp>/results.jsonl

Each run is compared with the median of the previous runs (up to 7). A
regression is a median slowdown above `threshold` percent for an operation
whose baseline is at least 0.01 s. Without `--fail` regressions are warnings,
so a single noisy night does not fail the schedule.
"""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from statistics import median

MIN_BASELINE_SECONDS = 0.01
MAX_HISTORY_RUNS = 7


def load_run(path: Path) -> dict[tuple[int, str], float]:
    values: dict[tuple[int, str], list[float]] = {}
    with path.open(encoding="utf-8") as handle:
        for line in handle:
            line = line.strip()
            if not line:
                continue
            row = json.loads(line)
            wall = row.get("wall_s")
            if row.get("rc") != 0 or wall is None:
                continue
            values.setdefault((int(row["n"]), row["op"]), []).append(float(wall))
    return {key: median(items) for key, items in values.items()}


def load_sizes(path: Path) -> dict[str, float]:
    sizes: dict[str, float] = {}
    with path.open(encoding="utf-8") as handle:
        for line in handle:
            row = json.loads(line)
            if row.get("op", "").startswith("size_") and row.get("bytes") is not None:
                sizes[row["op"]] = float(row["bytes"])
    return sizes


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--history", required=True, help="history root (mode directory)")
    parser.add_argument("--threshold", type=float, default=20.0, help="regression percent")
    parser.add_argument("--fail", action="store_true", help="exit 1 on regressions")
    parser.add_argument("--runs", type=int, default=MAX_HISTORY_RUNS)
    args = parser.parse_args()

    history = Path(args.history)
    runs = sorted(path for path in history.iterdir() if (path / "results.jsonl").is_file())
    if not runs:
        print(f"no results under {history}", file=sys.stderr)
        return 2
    if len(runs) < 2:
        print("only one run in history; nothing to compare", file=sys.stderr)
        return 0

    current_dir = runs[-1]
    previous = runs[-(args.runs + 1) : -1]
    current = load_run(current_dir / "results.jsonl")
    prior_runs = [load_run(path / "results.jsonl") for path in previous]

    keys = sorted(key for key in current if not key[1].startswith("size_"))
    print(f"current: {current_dir.name}  baseline runs: {len(previous)}")
    print()
    print(f"{'n':>8} {'op':28} {'current':>10} {'baseline':>10} {'delta':>8}")
    regressions: list[tuple[int, str, float, float, float]] = []
    for key in keys:
        n, op = key
        cur = current[key]
        baseline_values = [run[key] for run in prior_runs if key in run]
        if not baseline_values:
            continue
        base = median(baseline_values)
        if base < MIN_BASELINE_SECONDS:
            delta = 0.0
        else:
            delta = (cur - base) / base * 100.0
        mark = ""
        if base >= MIN_BASELINE_SECONDS and delta > args.threshold:
            mark = "  REGRESSION"
            regressions.append((n, op, cur, base, delta))
        print(f"{n:>8} {op:28} {cur:>9.3f}s {base:>9.3f}s {delta:>+7.1f}%{mark}")

    sizes = load_sizes(current_dir / "results.jsonl")
    if sizes:
        print()
        for name in sorted(sizes):
            print(f"{name:28} {sizes[name] / (1024 * 1024):.1f} MiB")

    summary = current_dir / "summary.md"
    with summary.open("w", encoding="utf-8") as handle:
        handle.write(f"# nightly benchmark {current_dir.name}\n\n")
        handle.write("| n | op | current | baseline | delta |\n|---:|---|---:|---:|---:|\n")
        for key in keys:
            n, op = key
            cur = current[key]
            baseline_values = [run[key] for run in prior_runs if key in run]
            if not baseline_values:
                continue
            base = median(baseline_values)
            delta = 0.0 if base < MIN_BASELINE_SECONDS else (cur - base) / base * 100.0
            handle.write(f"| {n} | {op} | {cur:.3f} s | {base:.3f} s | {delta:+.1f}% |\n")
        if regressions:
            handle.write("\n## regressions\n\n")
            for n, op, cur, base, delta in regressions:
                handle.write(f"- {n} {op}: {base:.3f} s -> {cur:.3f} s ({delta:+.1f}%)\n")
    print(f"\nsummary: {summary}")

    if regressions:
        print(f"\n{len(regressions)} regression(s) beyond {args.threshold:g}%", file=sys.stderr)
        if args.fail:
            return 1
    else:
        print("\nno regressions beyond threshold")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
