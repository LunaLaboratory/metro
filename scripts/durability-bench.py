#!/usr/bin/env python3
"""Durability comparison benchmark (D30 / W5 O0).

Measures the same workload under ``durability.mode = critical`` and
``durability.mode = unsafe`` so the two rows can be compared directly. The
repository is created with ``metro init --durability <mode>`` and the mode is
re-read with ``metro config get durability.mode`` before the run starts, so a
stale binary fails loudly instead of producing a mislabelled row.

    # WSL2 / ext4, release build (official numbers)
    python3 scripts/durability-bench.py --repeats 3

    # non-root: page cache is not dropped, the result is warm
    python3 scripts/durability-bench.py --cold

The clock is ``time.perf_counter`` (CLOCK_MONOTONIC). gc / pack / prune are
critical by design even in unsafe mode, so they are measured to show the
absence of a speed-up rather than as an unsafe optimisation target.

Output: ``<root>/results.jsonl`` (one row per measured command) and
``<root>/summary.md`` (median per operation).
"""

from __future__ import annotations

import argparse
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path

DEFAULT_ROOT = "/home/nekomakura/durability-bench"
DEFAULT_BIN = "/home/nekomakura/metro-target/release/metro"
DIRS = 100

MODES = ("critical", "unsafe")


def repo_binary() -> str:
    return os.environ.get("METRO_BIN", DEFAULT_BIN)


def write_dataset(repo: Path, files: int, version: int = 1) -> None:
    per_dir = max(1, (files + DIRS - 1) // DIRS)
    for index in range(files):
        directory = repo / f"d{index // per_dir}"
        if index % per_dir == 0:
            directory.mkdir(exist_ok=True)
        (directory / f"f{index}.txt").write_text(
            f"file {index} v{version}\n", encoding="utf-8"
        )


def can_drop_caches() -> bool:
    if hasattr(os, "geteuid") and os.geteuid() == 0:
        return True
    try:
        result = subprocess.run(
            ["sudo", "-n", "true"], capture_output=True, timeout=10
        )
        return result.returncode == 0
    except (OSError, subprocess.SubprocessError):
        return False


def drop_caches() -> None:
    subprocess.run(["sync"], check=True)
    cmd = ["sh", "-c", "echo 3 > /proc/sys/vm/drop_caches"]
    if hasattr(os, "geteuid") and os.geteuid() != 0:
        cmd = ["sudo", "-n", *cmd]
    subprocess.run(cmd, check=True, capture_output=True)


def run(binary: str, repo: Path, argv: list[str], timeout: float):
    env = {
        **os.environ,
        "LC_ALL": "C",
        "METRO_USER_NAME": "bench",
        "METRO_USER_EMAIL": "bench@example.com",
    }
    started = time.perf_counter()
    completed = subprocess.run(
        [binary, *argv],
        cwd=repo,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    wall = time.perf_counter() - started
    if completed.returncode != 0:
        raise SystemExit(
            f"command failed ({completed.returncode}): {binary} {' '.join(argv)}\n"
            f"stdout:\n{completed.stdout}\nstderr:\n{completed.stderr}"
        )
    return wall


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter
    )
    parser.add_argument("--sizes", default="100000")
    parser.add_argument("--modes", default=",".join(MODES))
    parser.add_argument("--repeats", type=int, default=3)
    parser.add_argument("--root", default=os.environ.get("DURABILITY_BENCH_ROOT", DEFAULT_ROOT))
    parser.add_argument("--bin", default=None, help="metro binary (default: METRO_BIN)")
    parser.add_argument(
        "--cold",
        action="store_true",
        help="drop the page cache before add (needs root or passwordless sudo)",
    )
    parser.add_argument(
        "--interleave",
        action="store_true",
        help="alternate modes per repeat (avoids host drift on NTFS)",
    )
    parser.add_argument("--timeout", type=float, default=3600)
    args = parser.parse_args()

    binary = args.bin or repo_binary()
    if not Path(binary).is_file():
        raise SystemExit(f"metro binary not found: {binary}")
    sizes = [int(value) for value in args.sizes.split(",") if value.strip()]
    modes = [value.strip() for value in args.modes.split(",") if value.strip()]
    for mode in modes:
        if mode not in MODES:
            raise SystemExit(f"unknown mode: {mode}")

    root = Path(args.root)
    root.mkdir(parents=True, exist_ok=True)
    results_path = root / "results.jsonl"
    results_path.write_text("", encoding="utf-8")
    rows: list[dict] = []

    cold = args.cold and can_drop_caches()
    if args.cold and not cold:
        print("warning: --cold requested but drop_caches is not available; measuring warm")

    version = subprocess.run(
        [binary, "--version"], capture_output=True, text=True
    ).stdout.strip()
    print(f"metro: {version} ({binary})")
    print(f"host: {platform.platform()} / {platform.machine()}")
    print(f"root: {root}")
    print(f"temp: {'cold' if cold else 'warm'}, repeats: {args.repeats}")

    def measure(repo: Path, mode: str, n: int, repeat: int, op: str, argv: list[str]) -> None:
        wall = run(binary, repo, argv, args.timeout)
        rows.append(
            dict(
                vcs="metro",
                mode=mode,
                n=n,
                repeat=repeat,
                op=op,
                argv=argv,
                wall_s=round(wall, 4),
                temp="cold" if cold else "warm",
            )
        )
        with results_path.open("a", encoding="utf-8") as handle:
            handle.write(json.dumps(rows[-1]) + "\n")
        print(f"  {op}: {wall:.3f}s", flush=True)

    def run_one(mode: str, n: int, repeat: int) -> None:
        label = f"{mode}-n{n}-r{repeat}"
        repo = root / label
        print(f"run {label}")
        shutil.rmtree(repo, ignore_errors=True)
        repo.mkdir(parents=True)
        run(binary, repo, ["init", "--durability", mode], args.timeout)
        reported = subprocess.run(
            [binary, "config", "get", "durability.mode"],
            cwd=repo,
            capture_output=True,
            text=True,
        ).stdout.strip()
        if reported != mode:
            raise SystemExit(
                f"durability mismatch: init {mode}, config get {reported!r}"
            )

        write_dataset(repo, n, 1)
        if cold:
            drop_caches()
        measure(repo, mode, n, repeat, "add_initial", ["add", "."])
        measure(repo, mode, n, repeat, "commit_initial", ["commit", "-m", "v1"])
        measure(repo, mode, n, repeat, "status", ["status", "--short"])
        measure(repo, mode, n, repeat, "diff", ["diff"])
        measure(repo, mode, n, repeat, "fsck", ["fsck"])

        write_dataset(repo, n, 2)
        measure(repo, mode, n, repeat, "add_modified", ["add", "."])
        measure(repo, mode, n, repeat, "commit_modified", ["commit", "-m", "v2"])

        # `log --json` lists newest first: v2 then v1.
        result = subprocess.run(
            [binary, "log", "--json"], cwd=repo, capture_output=True, text=True
        )
        commits = json.loads(result.stdout)["commits"]
        v2_id, v1_id = commits[0]["id"], commits[1]["id"]
        measure(repo, mode, n, repeat, "checkout", ["checkout", "--force", v1_id])
        measure(repo, mode, n, repeat, "checkout_back", ["checkout", "--force", v2_id])

        # gc / pack / prune stay critical in both modes.
        measure(repo, mode, n, repeat, "gc_pack", ["gc", "--pack"])
        measure(repo, mode, n, repeat, "gc_prune_packed", ["gc", "--prune-packed"])

    if args.interleave:
        for n in sizes:
            for repeat in range(args.repeats):
                order = modes if repeat % 2 == 0 else list(reversed(modes))
                for mode in order:
                    run_one(mode, n, repeat)
    else:
        for mode in modes:
            for n in sizes:
                for repeat in range(args.repeats):
                    run_one(mode, n, repeat)

    (root / "results.jsonl").write_text(
        "\n".join(json.dumps(row) for row in rows) + "\n", encoding="utf-8"
    )

    ops = [
        "add_initial",
        "commit_initial",
        "status",
        "diff",
        "fsck",
        "add_modified",
        "commit_modified",
        "checkout",
        "checkout_back",
        "gc_pack",
        "gc_prune_packed",
    ]
    lines = [
        "| op | " + " | ".join(modes) + " |",
        "|---|" + "---:|" * len(modes),
    ]
    for op in ops:
        cells = []
        for mode in modes:
            values = [
                row["wall_s"]
                for row in rows
                if row["mode"] == mode and row["n"] == sizes[-1] and row["op"] == op
            ]
            cells.append(f"{statistics.median(values):.3f}" if values else "-")
        lines.append(f"| {op} | " + " | ".join(cells) + " |")
    summary = "\n".join(lines)
    (root / "summary.md").write_text(summary + "\n", encoding="utf-8")
    print()
    print(summary)
    return 0


if __name__ == "__main__":
    sys.exit(main())
