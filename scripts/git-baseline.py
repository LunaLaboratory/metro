#!/usr/bin/env python3
"""Git baseline for the metro benchmarks.

Measures Git on the same synthetic workload as the metro scripts: N unique
small files in 100 directories, WSL2/ext4, monotonic wall clock. The point is
an in-repo competitor baseline, not a portable Git benchmark.

Two durability modes are measured:

* ``default``  - Git's default ``core.fsync`` (the configuration that lost
  loose objects in the QEMU power-cut report).
* ``fsync-all`` - ``core.fsync=all``, which is the closest match to metro's
  ``critical`` mode (object fsync + ref flush).

Cold operations drop the page cache (requires root). Warm operations run with
the cache as-is. The report marks which is which; do not compare a cold number
with a warm one.

Usage:
    sudo python3 scripts/git-baseline.py --sizes 1000,10000,100000 \
        --modes default,fsync-all --out /home/nekomakura/git-baseline

Outputs ``<out>/results.jsonl`` (one record per operation) and a markdown
summary on stdout.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import time
from pathlib import Path

GIT = os.environ.get("GIT_BIN", "git")


class Recorder:
    def __init__(self, path: Path) -> None:
        self.path = path
        self.rows: list[dict] = []
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("", encoding="utf-8")

    def add(self, **row) -> None:
        self.rows.append(row)
        with self.path.open("a", encoding="utf-8") as handle:
            handle.write(json.dumps(row, ensure_ascii=False) + "\n")


def run(repo: Path, args: list[str], *, timeout: float = 3600) -> tuple[float, int, str]:
    started = time.perf_counter()
    try:
        completed = subprocess.run(
            [GIT, *args],
            cwd=str(repo),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            env={**os.environ, "LC_ALL": "C", "TZ": "UTC", "GIT_TERMINAL_PROMPT": "0"},
        )
        elapsed = time.perf_counter() - started
        return elapsed, completed.returncode, (completed.stderr or "")[-400:]
    except subprocess.TimeoutExpired:
        return timeout, 124, "timed out"


def cold() -> bool:
    """Drop the page cache. Returns False when not permitted."""
    if os.geteuid() != 0:
        return False
    try:
        subprocess.run(["sync"], check=True, timeout=600)
        with open("/proc/sys/vm/drop_caches", "w", encoding="ascii") as handle:
            handle.write("3\n")
        return True
    except (OSError, subprocess.SubprocessError):
        return False


def write_dataset(repo: Path, files: int, dirs: int = 100) -> None:
    per_dir = max(1, (files + dirs - 1) // dirs)
    for index in range(files):
        directory = repo / f"d{index // per_dir}"
        directory.mkdir(exist_ok=True)
        (directory / f"f{index}.txt").write_text(f"file {index}\n", encoding="utf-8")


def modify_dataset(repo: Path, files: int, dirs: int = 100) -> None:
    per_dir = max(1, (files + dirs - 1) // dirs)
    for index in range(files):
        (repo / f"d{index // per_dir}" / f"f{index}.txt").write_text(
            f"file {index} v2\n", encoding="utf-8"
        )


def du(path: Path, allocated: bool) -> int:
    if not path.exists():
        return 0
    if allocated:
        out = subprocess.run(
            ["du", "-s", "-B1", str(path)], capture_output=True, text=True
        ).stdout
    else:
        out = subprocess.run(
            ["du", "-s", "--apparent-size", "-B1", str(path)],
            capture_output=True,
            text=True,
        ).stdout
    try:
        return int(out.split()[0])
    except (IndexError, ValueError):
        return 0


def init_repo(repo: Path, mode: str) -> None:
    shutil.rmtree(repo, ignore_errors=True)
    repo.mkdir(parents=True)
    subprocess.run([GIT, "init", "-q", "-b", "main"], cwd=repo, check=True)
    subprocess.run([GIT, "config", "user.name", "bench"], cwd=repo, check=True)
    subprocess.run([GIT, "config", "user.email", "bench@example.com"], cwd=repo, check=True)
    # Keep auto-gc out of the measured commit path.
    subprocess.run([GIT, "config", "gc.auto", "0"], cwd=repo, check=True)
    if mode == "fsync-all":
        subprocess.run([GIT, "config", "core.fsync", "all"], cwd=repo, check=True)
    else:
        subprocess.run([GIT, "config", "--unset", "core.fsync"], cwd=repo, check=False)


def measure(
    rec: Recorder,
    repo: Path,
    n: int,
    mode: str,
    repeat: int,
    op: str,
    args: list[str],
    *,
    is_cold: bool,
    timeout: float,
) -> tuple[float, int]:
    if is_cold:
        cold()
    elapsed, code, err = run(repo, args, timeout=timeout)
    rec.add(n=n, mode=mode, repeat=repeat, op=op, wall_s=round(elapsed, 4), rc=code, err=err)
    return elapsed, code


def one_run(
    rec: Recorder,
    root: Path,
    n: int,
    mode: str,
    repeat: int,
    timeout: float,
) -> None:
    repo = root / f"n{n}-{mode}-r{repeat}"
    init_repo(repo, mode)
    write_dataset(repo, n)

    measure(rec, repo, n, mode, repeat, "status_before", ["status", "--porcelain"], is_cold=False, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "add_initial", ["add", "."], is_cold=True, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "commit_initial", ["commit", "-qm", "v1"], is_cold=False, timeout=timeout)
    v1 = subprocess.run(
        [GIT, "rev-parse", "HEAD"], cwd=repo, capture_output=True, text=True
    ).stdout.strip()
    measure(rec, repo, n, mode, repeat, "status_clean", ["status", "--porcelain"], is_cold=False, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "diff_clean", ["diff"], is_cold=False, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "log", ["log", "--oneline", "-n", "50"], is_cold=False, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "branch_create", ["branch", "bench"], is_cold=False, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "tag_create", ["tag", "bench-tag"], is_cold=False, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "tag_list", ["tag", "--list"], is_cold=False, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "switch_same", ["checkout", "-q", "main"], is_cold=False, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "status_post", ["status", "--porcelain"], is_cold=False, timeout=timeout)

    modify_dataset(repo, n)
    measure(rec, repo, n, mode, repeat, "status_modified", ["status", "--porcelain"], is_cold=False, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "diff_modified", ["diff", "--stat"], is_cold=False, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "add_modified", ["add", "."], is_cold=False, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "commit_modified", ["commit", "-qm", "v2"], is_cold=False, timeout=timeout)

    measure(rec, repo, n, mode, repeat, "checkout_v1", ["checkout", "-q", v1], is_cold=True, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "checkout_main", ["checkout", "-q", "main"], is_cold=True, timeout=timeout)

    loose_logical = du(repo / ".git", allocated=False)
    loose_alloc = du(repo / ".git", allocated=True)
    rec.add(n=n, mode=mode, repeat=repeat, op="size_loose_logical", wall_s=0, rc=0, bytes=loose_logical, err="")
    rec.add(n=n, mode=mode, repeat=repeat, op="size_loose_allocated", wall_s=0, rc=0, bytes=loose_alloc, err="")

    elapsed, code = measure(rec, repo, n, mode, repeat, "gc", ["gc", "-q"], is_cold=True, timeout=timeout)
    measure(rec, repo, n, mode, repeat, "fsck", ["fsck", "--full", "--no-progress"], is_cold=True, timeout=timeout)
    packed_logical = du(repo / ".git", allocated=False)
    packed_alloc = du(repo / ".git", allocated=True)
    rec.add(n=n, mode=mode, repeat=repeat, op="size_packed_logical", wall_s=0, rc=0, bytes=packed_logical, err="")
    rec.add(n=n, mode=mode, repeat=repeat, op="size_packed_allocated", wall_s=0, rc=0, bytes=packed_alloc, err="")
    if code != 0:
        pass


def summarize(rows: list[dict]) -> str:
    def median(n: int, mode: str, op: str) -> float | None:
        values = [
            row["wall_s"]
            for row in rows
            if row["n"] == n and row["mode"] == mode and row["op"] == op and row["rc"] == 0
        ]
        return statistics.median(values) if values else None

    ops = [
        ("status_before", "warm"),
        ("add_initial", "cold"),
        ("commit_initial", "warm"),
        ("status_clean", "warm"),
        ("diff_clean", "warm"),
        ("log", "warm"),
        ("branch_create", "warm"),
        ("tag_create", "warm"),
        ("switch_same", "warm"),
        ("diff_modified", "warm"),
        ("add_modified", "warm"),
        ("commit_modified", "warm"),
        ("checkout_v1", "cold"),
        ("checkout_main", "cold"),
        ("gc", "cold"),
        ("fsck", "cold"),
    ]
    sizes = sorted({row["n"] for row in rows})
    modes = sorted({row["mode"] for row in rows})
    lines = []
    lines.append("| operation | temp | " + " | ".join(f"{mode} n={n}" for mode in modes for n in sizes) + " |")
    lines.append("|---|---|" + "---:|" * (len(modes) * len(sizes)))
    for op, temp in ops:
        cells = []
        for mode in modes:
            for n in sizes:
                value = median(n, mode, op)
                cells.append("–" if value is None else f"{value:.3f}")
        lines.append(f"| {op} | {temp} | " + " | ".join(cells) + " |")
    for key in ("size_loose_logical", "size_loose_allocated", "size_packed_logical", "size_packed_allocated"):
        cells = []
        for mode in modes:
            for n in sizes:
                values = [row["bytes"] for row in rows if row["n"] == n and row["mode"] == mode and row["op"] == key]
                cells.append("–" if not values else f"{values[0] / (1024 * 1024):.1f}")
        lines.append(f"| {key} (MiB) | – | " + " | ".join(cells) + " |")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--sizes", default="1000,10000,100000")
    parser.add_argument("--modes", default="default,fsync-all")
    parser.add_argument("--root", default=os.environ.get("GIT_BENCH_ROOT", "/home/nekomakura/git-baseline"))
    parser.add_argument("--out", default=None)
    parser.add_argument("--repeats", default="1000:3,10000:2,100000:1")
    parser.add_argument("--timeout", type=float, default=3600)
    args = parser.parse_args()

    sizes = [int(value.strip()) for value in args.sizes.split(",") if value.strip()]
    modes = [value.strip() for value in args.modes.split(",") if value.strip()]
    repeats: dict[int, int] = {}
    for item in args.repeats.split(","):
        size, count = item.split(":")
        repeats[int(size)] = int(count)

    root = Path(args.root)
    out = Path(args.out) if args.out else root
    out.mkdir(parents=True, exist_ok=True)
    rec = Recorder(out / "results.jsonl")

    print(f"git: {subprocess.run([GIT, '--version'], capture_output=True, text=True).stdout.strip()}")
    print(f"root: {root}")
    print(f"cold cache: {'yes' if os.geteuid() == 0 else 'no (not root; measuring warm)'}")

    for mode in modes:
        for n in sizes:
            for repeat in range(repeats.get(n, 1)):
                print(f"run n={n} mode={mode} repeat={repeat + 1}", flush=True)
                one_run(rec, root, n, mode, repeat, args.timeout)

    summary = summarize(rec.rows)
    (out / "summary.md").write_text(summary + "\n", encoding="utf-8")
    print()
    print(summary)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
