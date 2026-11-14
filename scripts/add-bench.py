#!/usr/bin/env python3
"""Focused add benchmark: cold/warm, Git durability modes, metro workers.

The full baseline (scripts/baseline.py) runs 16 operations. This script measures
only the staging path (`add`, `commit`, `add` again) so that expensive variants
(cold/warm, METRO_WORKERS, large files) can be measured without paying for
checkout/gc/fsck.

    sudo python3 scripts/add-bench.py --vcs both --sizes 100000 --temp warm
    sudo python3 scripts/add-bench.py --vcs metro --sizes 10000 --workers 1,4,16
    sudo python3 scripts/add-bench.py --vcs both --dataset large --sizes 100

Reuses the adapters and dataset helpers from scripts/baseline.py.
"""

from __future__ import annotations

import argparse
import json
import os
import statistics
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import baseline  # noqa: E402
from baseline import (  # noqa: E402
    GitAdapter,
    MetroAdapter,
    Recorder,
    cold,
    du,
    modify_dataset,
    modify_dataset_large,
    run,
    write_dataset,
    write_dataset_large,
)


def timed(repo: Path, binary: str, argv: list[str], timeout: float):
    return run(binary, repo, argv, timeout=timeout)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--vcs", default="both", choices=["git", "metro", "both"])
    parser.add_argument("--sizes", default="100000")
    parser.add_argument("--modes", default="default,fsync-all")
    parser.add_argument("--temp", default="cold", choices=["cold", "warm"])
    parser.add_argument("--workers", default="", help="comma-separated METRO_WORKERS values")
    parser.add_argument("--dataset", choices=["small", "large"], default="small")
    parser.add_argument("--repeats", type=int, default=1)
    parser.add_argument("--gc", action="store_true", help="also measure gc + fsck + packed size")
    parser.add_argument("--initial-only", action="store_true", help="skip the modified add phase")
    parser.add_argument("--root", default=os.environ.get("ADD_BENCH_ROOT", "/home/nekomakura/add-bench"))
    parser.add_argument("--out", default=None)
    parser.add_argument("--timeout", type=float, default=3600)
    args = parser.parse_args()

    sizes = [int(value) for value in args.sizes.split(",") if value.strip()]
    requested_modes = [value.strip() for value in args.modes.split(",") if value.strip()]
    workers = [value.strip() for value in args.workers.split(",") if value.strip()]

    root = Path(args.root)
    out = Path(args.out) if args.out else root
    out.mkdir(parents=True, exist_ok=True)
    rec = Recorder(out / "results.jsonl")

    adapters = []
    if args.vcs in ("git", "both"):
        adapters.append(GitAdapter())
    if args.vcs in ("metro", "both"):
        adapters.append(MetroAdapter())

    print(f"git: {baseline.GIT}")
    print(f"metro: {baseline.METRO}")
    print(f"dataset: {args.dataset}, temp: {args.temp}")

    for adapter in adapters:
        modes = adapter.modes() if adapter.name == "metro" else [m for m in requested_modes if m in adapter.modes()]
        worker_values = [""] if adapter.name == "git" else (workers or [""])
        for mode in modes:
            for worker in worker_values:
                baseline.EXTRA_ENV.clear()
                if worker:
                    baseline.EXTRA_ENV["METRO_WORKERS"] = worker
                for size in sizes:
                    for repeat in range(args.repeats):
                        label = f"{adapter.name}-n{size}-{mode}-w{worker or 'def'}-r{repeat}"
                        repo = root / label
                        print(f"run {label}", flush=True)
                        adapter.init(repo, mode)
                        if args.dataset == "large":
                            write_dataset_large(repo, size)
                        else:
                            write_dataset(repo, size)

                        if args.temp == "cold":
                            cold()
                        wall, code, _, err = timed(repo, adapter.binary, adapter.argv("add"), args.timeout)
                        rec.add(vcs=adapter.name, mode=mode, workers=worker, n=size, repeat=repeat,
                                op="add_initial", wall_s=round(wall, 4), rc=code, err=err, dataset=args.dataset, temp=args.temp)
                        if code != 0:
                            continue

                        wall, code, _, err = timed(repo, adapter.binary, adapter.argv("commit", "v1"), args.timeout)
                        rec.add(vcs=adapter.name, mode=mode, workers=worker, n=size, repeat=repeat,
                                op="commit_initial", wall_s=round(wall, 4), rc=code, err=err, dataset=args.dataset, temp=args.temp)

                        if args.initial_only:
                            continue

                        if args.dataset == "large":
                            modify_dataset_large(repo, size)
                        else:
                            modify_dataset(repo, size)
                        wall, code, _, err = timed(repo, adapter.binary, adapter.argv("add"), args.timeout)
                        rec.add(vcs=adapter.name, mode=mode, workers=worker, n=size, repeat=repeat,
                                op="add_modified", wall_s=round(wall, 4), rc=code, err=err, dataset=args.dataset, temp=args.temp)
                        if code != 0:
                            continue
                        wall, code, _, err = timed(repo, adapter.binary, adapter.argv("commit", "v2"), args.timeout)
                        rec.add(vcs=adapter.name, mode=mode, workers=worker, n=size, repeat=repeat,
                                op="commit_modified", wall_s=round(wall, 4), rc=code, err=err, dataset=args.dataset, temp=args.temp)

                        if args.gc:
                            import time as _time

                            started = _time.perf_counter()
                            if adapter.name == "metro":
                                for command in adapter.gc_sequence():
                                    run(adapter.binary, repo, command, timeout=args.timeout)
                            else:
                                run(adapter.binary, repo, adapter.argv("gc"), timeout=args.timeout)
                            gc_wall = _time.perf_counter() - started
                            rec.add(vcs=adapter.name, mode=mode, workers=worker, n=size, repeat=repeat,
                                    op="gc", wall_s=round(gc_wall, 4), rc=0, err="", dataset=args.dataset, temp=args.temp)
                            wall, code, _, err = timed(repo, adapter.binary, adapter.argv("fsck"), args.timeout)
                            rec.add(vcs=adapter.name, mode=mode, workers=worker, n=size, repeat=repeat,
                                    op="fsck", wall_s=round(wall, 4), rc=code, err=err, dataset=args.dataset, temp=args.temp)
                            size_path = adapter.size_path(repo)
                            rec.add(vcs=adapter.name, mode=mode, workers=worker, n=size, repeat=repeat,
                                    op="size_packed_logical", wall_s=0, rc=0, bytes=du(size_path, False), err="",
                                    dataset=args.dataset, temp=args.temp)

    # Summary: one row per (vcs, mode, workers, n).
    summary_ops = ["add_initial", "commit_initial", "add_modified", "commit_modified"]
    if args.gc:
        summary_ops += ["gc", "fsck"]
    labels = {
        "add_initial": "add",
        "commit_initial": "commit",
        "add_modified": "add (modified)",
        "commit_modified": "commit (modified)",
        "gc": "gc",
        "fsck": "fsck",
    }
    groups = sorted({(r["vcs"], r["mode"], r["workers"], r["n"]) for r in rec.rows})
    lines = ["| vcs | mode | workers | n | " + " | ".join(labels[op] for op in summary_ops) + " |",
             "|---|---|---|---:|" + "---:|" * len(summary_ops)]
    for vcs, mode, workers, n in groups:
        cells = []
        for op in summary_ops:
            values = [r["wall_s"] for r in rec.rows
                      if r["vcs"] == vcs and r["mode"] == mode and r["workers"] == workers
                      and r["n"] == n and r["op"] == op and r.get("rc") == 0]
            cells.append(f"{statistics.median(values):.3f}" if values else "–")
        lines.append(f"| {vcs} | {mode} | {workers or '-'} | {n} | " + " | ".join(cells) + " |")
    summary = "\n".join(lines)
    (out / "summary.md").write_text(summary + "\n", encoding="utf-8")
    print()
    print(summary)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
