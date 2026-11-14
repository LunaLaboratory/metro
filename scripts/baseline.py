#!/usr/bin/env python3
"""Competitor baseline: Git measured with metro's own benchmark harness.

The external VCS benchmark is advisory; this script measures Git locally on the
same workload, filesystem, clock and cache policy as the metro benchmarks. It
also measures metro with the same operation sequence so the table is directly
comparable.

Durability modes:

* Git ``default``   - Git's default ``core.fsync`` (the configuration that lost
  loose objects in the QEMU power-cut experiment).
* Git ``fsync-all`` - ``core.fsync=all``, the closest match to metro's
  ``critical`` mode (object fsync + ref flush).
* metro ``critical`` - metro's only mode.

Cold operations drop the page cache (root). Warm operations keep it. The
summary marks the temperature; do not compare across temperatures.

    sudo python3 scripts/baseline.py --vcs both --modes default,fsync-all

Outputs ``<out>/results.jsonl`` and ``<out>/summary.md``.
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import statistics
import subprocess
import time
from pathlib import Path

GIT = os.environ.get("GIT_BIN", "git")
METRO = os.environ.get("METRO_BIN", "/home/nekomakura/metro-target/release/metro")
EXTRA_ENV: dict[str, str] = {}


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


def run(binary: str, repo: Path, args: list[str], *, timeout: float = 3600):
    started = time.perf_counter()
    env = {
        **os.environ,
        "LC_ALL": "C",
        "TZ": "UTC",
        "GIT_TERMINAL_PROMPT": "0",
        "METRO_USER_NAME": "bench",
        "METRO_USER_EMAIL": "bench@example.com",
        **EXTRA_ENV,
    }
    try:
        completed = subprocess.run(
            [binary, *args],
            cwd=str(repo),
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            env=env,
        )
        return (
            time.perf_counter() - started,
            completed.returncode,
            (completed.stdout or "")[-20000:],
            (completed.stderr or "")[-2000:],
        )
    except subprocess.TimeoutExpired:
        return timeout, 124, "", "timed out"


def cold() -> bool:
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


def write_dataset_large(repo: Path, files: int, mebibytes: int = 2) -> None:
    import random

    repo.mkdir(exist_ok=True)
    for index in range(files):
        payload = random.Random(index).randbytes(mebibytes * 1024 * 1024)
        (repo / f"f{index}.bin").write_bytes(payload)


def modify_dataset_large(repo: Path, files: int, mebibytes: int = 2) -> None:
    import random

    for index in range(files):
        payload = random.Random(index + 10_000).randbytes(mebibytes * 1024 * 1024)
        (repo / f"f{index}.bin").write_bytes(payload)


def du(path: Path, allocated: bool) -> int:
    if not path.exists():
        return 0
    flag = "-B1" if allocated else "--apparent-size"
    out = subprocess.run(
        ["du", "-s", flag, "-B1", str(path)] if allocated else ["du", "-s", "--apparent-size", "-B1", str(path)],
        capture_output=True,
        text=True,
    ).stdout
    try:
        return int(out.split()[0])
    except (IndexError, ValueError):
        return 0


class GitAdapter:
    name = "git"
    binary = GIT

    def modes(self) -> list[str]:
        return ["default", "committed", "fsync-all"]

    def size_path(self, repo: Path) -> Path:
        return repo / ".git"

    def init(self, repo: Path, mode: str) -> None:
        shutil.rmtree(repo, ignore_errors=True)
        repo.mkdir(parents=True)
        subprocess.run([GIT, "init", "-q", "-b", "main"], cwd=repo, check=True)
        subprocess.run([GIT, "config", "user.name", "bench"], cwd=repo, check=True)
        subprocess.run([GIT, "config", "user.email", "bench@example.com"], cwd=repo, check=True)
        subprocess.run([GIT, "config", "gc.auto", "0"], cwd=repo, check=True)
        if mode == "fsync-all":
            subprocess.run([GIT, "config", "core.fsync", "all"], cwd=repo, check=True)
        elif mode == "committed":
            subprocess.run([GIT, "config", "core.fsync", "committed"], cwd=repo, check=True)
        else:
            subprocess.run([GIT, "config", "--unset", "core.fsync"], cwd=repo, check=False)

    def argv(self, op: str, arg: str | None = None) -> list[str]:
        return {
            "status": ["status", "--porcelain"],
            "add": ["add", "."],
            "commit": ["commit", "-qm", arg or "commit"],
            "diff": ["diff"],
            "log": ["log", "--oneline", "-n", "50"],
            "branch": ["branch", "bench"],
            "tag": ["tag", "bench-tag"],
            "tag_list": ["tag", "--list"],
            "switch_same": ["checkout", "-q", "main"],
            "checkout": ["checkout", "-q", arg or "HEAD"],
            "gc": ["gc", "-q"],
            "fsck": ["fsck", "--full", "--no-progress"],
        }[op]

    def rev(self, repo: Path) -> str:
        return subprocess.run(
            [GIT, "rev-parse", "HEAD"], cwd=repo, capture_output=True, text=True
        ).stdout.strip()


class MetroAdapter:
    name = "metro"
    binary = METRO

    def modes(self) -> list[str]:
        return ["critical"]

    def size_path(self, repo: Path) -> Path:
        return repo / ".metro"

    def init(self, repo: Path, mode: str) -> None:
        shutil.rmtree(repo, ignore_errors=True)
        repo.mkdir(parents=True)
        code = subprocess.run([METRO, "init"], cwd=repo, capture_output=True).returncode
        if code != 0:
            raise SystemExit(f"metro init failed: {code}")

    def argv(self, op: str, arg: str | None = None) -> list[str]:
        return {
            "status": ["status", "--short"],
            "add": ["add", "."],
            "commit": ["commit", "-m", arg or "commit"],
            "diff": ["diff"],
            "log": ["log", "--oneline", "-n", "50"],
            "branch": ["line", "add", "bench"],
            "tag": ["tag", "bench-tag"],
            "tag_list": ["tag"],
            "switch_same": None,
            "checkout": ["checkout", "--force", arg or "@"],
            "gc": ["gc", "--pack"],
            "fsck": ["fsck", "--all-lines"],
        }[op]

    def gc_sequence(self) -> list[list[str]]:
        # git gc packs and prunes loose copies; match the final state.
        return [["gc", "--pack"], ["gc", "--prune-packed"]]

    def rev(self, repo: Path) -> str:
        result = subprocess.run(
            [METRO, "log", "--json"], cwd=repo, capture_output=True, text=True
        )
        try:
            payload = json.loads(result.stdout)
            return payload["commits"][0]["id"].split(":")[-1]
        except (json.JSONDecodeError, KeyError, IndexError):
            return "@"


def measure(
    rec: Recorder,
    vcs: str,
    binary: str,
    repo: Path,
    n: int,
    mode: str,
    repeat: int,
    op: str,
    argv: list[str] | None,
    *,
    is_cold: bool,
    timeout: float,
) -> tuple[float, int]:
    if argv is None:
        rec.add(vcs=vcs, n=n, mode=mode, repeat=repeat, op=op, wall_s=None, rc=0, err="unsupported")
        return 0.0, 0
    if is_cold:
        cold()
    elapsed, code, _, err = run(binary, repo, argv, timeout=timeout)
    rec.add(vcs=vcs, n=n, mode=mode, repeat=repeat, op=op, wall_s=round(elapsed, 4), rc=code, err=err)
    return elapsed, code


def run_case(
    adapter,
    rec: Recorder,
    root: Path,
    n: int,
    mode: str,
    repeat: int,
    timeout: float,
    *,
    dataset: str = "small",
    warm_add: bool = False,
) -> None:
    repo = root / f"{adapter.name}-n{n}-{mode}-r{repeat}"
    adapter.init(repo, mode)
    if dataset == "large":
        write_dataset_large(repo, n)
    else:
        write_dataset(repo, n)
    common = dict(rec=rec, vcs=adapter.name, binary=adapter.binary, repo=repo, n=n, mode=mode, repeat=repeat, timeout=timeout)

    measure(**common, op="status_before", argv=adapter.argv("status"), is_cold=False)
    measure(**common, op="add_initial", argv=adapter.argv("add"), is_cold=not warm_add)
    measure(**common, op="commit_initial", argv=adapter.argv("commit", "v1"), is_cold=False)
    v1 = adapter.rev(repo)
    measure(**common, op="status_clean", argv=adapter.argv("status"), is_cold=False)
    measure(**common, op="diff_clean", argv=adapter.argv("diff"), is_cold=False)
    measure(**common, op="log", argv=adapter.argv("log"), is_cold=False)
    measure(**common, op="branch_create", argv=adapter.argv("branch"), is_cold=False)
    measure(**common, op="tag_create", argv=adapter.argv("tag"), is_cold=False)
    measure(**common, op="tag_list", argv=adapter.argv("tag_list"), is_cold=False)
    measure(**common, op="switch_same", argv=adapter.argv("switch_same"), is_cold=False)
    measure(**common, op="status_post", argv=adapter.argv("status"), is_cold=False)

    if dataset == "large":
        modify_dataset_large(repo, n)
    else:
        modify_dataset(repo, n)
    measure(**common, op="status_modified", argv=adapter.argv("status"), is_cold=False)
    measure(**common, op="diff_modified", argv=adapter.argv("diff"), is_cold=False)
    measure(**common, op="add_modified", argv=adapter.argv("add"), is_cold=False)
    measure(**common, op="commit_modified", argv=adapter.argv("commit", "v2"), is_cold=False)

    measure(**common, op="checkout_v1", argv=adapter.argv("checkout", v1), is_cold=True)
    measure(**common, op="checkout_back", argv=adapter.argv("checkout", "main" if adapter.name == "git" else "@"), is_cold=True)

    loose_logical = du(adapter.size_path(repo), allocated=False)
    loose_alloc = du(adapter.size_path(repo), allocated=True)
    rec.add(vcs=adapter.name, n=n, mode=mode, repeat=repeat, op="size_loose_logical", wall_s=0, rc=0, bytes=loose_logical, err="")
    rec.add(vcs=adapter.name, n=n, mode=mode, repeat=repeat, op="size_loose_allocated", wall_s=0, rc=0, bytes=loose_alloc, err="")

    if adapter.name == "git":
        measure(**common, op="gc", argv=adapter.argv("gc"), is_cold=True)
    else:
        # Sum the pack + prune phases into one gc wall time.
        if cold():
            pass
        started = time.perf_counter()
        codes = []
        for argv in adapter.gc_sequence():
            _, code, _, _ = run(adapter.binary, repo, argv, timeout=timeout)
            codes.append(code)
        elapsed = time.perf_counter() - started
        rec.add(vcs=adapter.name, n=n, mode=mode, repeat=repeat, op="gc", wall_s=round(elapsed, 4), rc=max(codes), err="")

    measure(**common, op="fsck", argv=adapter.argv("fsck"), is_cold=True)
    packed_logical = du(adapter.size_path(repo), allocated=False)
    packed_alloc = du(adapter.size_path(repo), allocated=True)
    rec.add(vcs=adapter.name, n=n, mode=mode, repeat=repeat, op="size_packed_logical", wall_s=0, rc=0, bytes=packed_logical, err="")
    rec.add(vcs=adapter.name, n=n, mode=mode, repeat=repeat, op="size_packed_allocated", wall_s=0, rc=0, bytes=packed_alloc, err="")


def summarize(rows: list[dict]) -> str:
    series = sorted({(row["vcs"], row["mode"]) for row in rows})
    sizes = sorted({row["n"] for row in rows})

    def median(vcs: str, mode: str, n: int, op: str):
        values = [
            row["wall_s"]
            for row in rows
            if row["vcs"] == vcs and row["mode"] == mode and row["n"] == n and row["op"] == op and row.get("rc") == 0 and row["wall_s"] is not None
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
        ("checkout_back", "cold"),
        ("gc", "cold"),
        ("fsck", "cold"),
    ]
    header = ["operation", "temp"] + [f"{vcs}/{mode} n={n}" for vcs, mode in series for n in sizes]
    lines = ["| " + " | ".join(header) + " |", "|---|---|" + "---:|" * (len(header) - 2)]
    for op, temp in ops:
        cells = []
        for vcs, mode in series:
            for n in sizes:
                value = median(vcs, mode, n, op)
                cells.append("–" if value is None else f"{value:.3f}")
        lines.append(f"| {op} | {temp} | " + " | ".join(cells) + " |")
    for key in ("size_loose_logical", "size_loose_allocated", "size_packed_logical", "size_packed_allocated"):
        cells = []
        for vcs, mode in series:
            for n in sizes:
                values = [
                    row["bytes"]
                    for row in rows
                    if row["vcs"] == vcs and row["mode"] == mode and row["n"] == n and row["op"] == key
                ]
                cells.append("–" if not values else f"{values[0] / (1024 * 1024):.1f}")
        lines.append(f"| {key} (MiB) | – | " + " | ".join(cells) + " |")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--vcs", default="both", choices=["git", "metro", "both"])
    parser.add_argument("--sizes", default="1000,10000,100000")
    parser.add_argument("--modes", default="default,fsync-all", help="Git modes; metro always uses critical")
    parser.add_argument("--root", default=os.environ.get("BASELINE_ROOT", "/home/nekomakura/baseline"))
    parser.add_argument("--out", default=None)
    parser.add_argument("--repeats", default="1000:3,10000:2,100000:1")
    parser.add_argument("--timeout", type=float, default=3600)
    parser.add_argument("--dataset", choices=["small", "large"], default="small")
    parser.add_argument("--warm-add", action="store_true", help="do not drop caches before add_initial")
    parser.add_argument("--env", action="append", default=[], help="extra env KEY=VALUE (e.g. METRO_WORKERS=4)")
    args = parser.parse_args()

    for item in args.env:
        key, value = item.split("=", 1)
        EXTRA_ENV[key] = value

    sizes = [int(value) for value in args.sizes.split(",") if value.strip()]
    repeats: dict[int, int] = {}
    for item in args.repeats.split(","):
        size, count = item.split(":")
        repeats[int(size)] = int(count)
    requested_modes = [value.strip() for value in args.modes.split(",") if value.strip()]

    root = Path(args.root)
    out = Path(args.out) if args.out else root
    out.mkdir(parents=True, exist_ok=True)
    rec = Recorder(out / "results.jsonl")

    adapters = []
    if args.vcs in ("git", "both"):
        adapters.append(GitAdapter())
    if args.vcs in ("metro", "both"):
        adapters.append(MetroAdapter())

    print(f"git: {subprocess.run([GIT, '--version'], capture_output=True, text=True).stdout.strip()}")
    print(f"metro: {subprocess.run([METRO, '--version'], capture_output=True, text=True).stdout.strip()}")
    print(f"root: {root}")
    print(f"cold cache: {'yes' if os.geteuid() == 0 else 'no (not root; measuring warm)'}")

    for adapter in adapters:
        modes = adapter.modes() if adapter.name == "metro" else [m for m in requested_modes if m in adapter.modes()]
        for mode in modes:
            for n in sizes:
                for repeat in range(repeats.get(n, 1)):
                    print(f"run {adapter.name} n={n} mode={mode} repeat={repeat + 1}", flush=True)
                    run_case(
                        adapter,
                        rec,
                        root,
                        n,
                        mode,
                        repeat,
                        args.timeout,
                        dataset=args.dataset,
                        warm_add=args.warm_add,
                    )

    summary = summarize(rec.rows)
    (out / "summary.md").write_text(summary + "\n", encoding="utf-8")
    print()
    print(summary)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
