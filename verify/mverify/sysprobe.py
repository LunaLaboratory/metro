from __future__ import annotations

import re
import shutil
import subprocess
from pathlib import Path
from typing import Optional

from .model import Result

TRACE_DEFAULT = "fsync,fdatasync,rename,renameat,renameat2,unlink,unlinkat,statx,newfstatat,openat,getdents64"

_LINE = re.compile(r"^\s*(?:\[pid\s+\d+\]\s*|\d+\s+)?([A-Za-z_][A-Za-z0-9_]*)\((.*)$")


def available() -> bool:
    return shutil.which("strace") is not None


def run(
    binary: Path,
    args: list[str],
    cwd: Path,
    env: dict,
    trace_path: Path,
    *,
    trace_expr: str = TRACE_DEFAULT,
    inject: Optional[str] = None,
    timeout: float = 120.0,
) -> Result:
    command = [
        "strace",
        "-f",
        "-o",
        str(trace_path),
        "-e",
        f"trace={trace_expr}",
    ]
    if inject:
        command += ["-e", f"inject={inject}"]
    command += [str(binary)] + [str(arg) for arg in args]
    try:
        completed = subprocess.run(
            command,
            cwd=str(cwd),
            env=env,
            capture_output=True,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
        )
        return Result(
            argv=[str(binary)] + [str(arg) for arg in args],
            code=completed.returncode,
            out=completed.stdout or "",
            err=completed.stderr or "",
            ms=0,
        )
    except subprocess.TimeoutExpired:
        return Result(
            argv=[str(binary)] + [str(arg) for arg in args],
            code=124,
            out="",
            err="strace timed out",
            ms=0,
            timed_out=True,
        )


def counts(trace_path: Path) -> dict[str, int]:
    out: dict[str, int] = {}
    try:
        text = trace_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return out
    for line in text.splitlines():
        match = _LINE.match(line)
        if not match:
            continue
        name = match.group(1)
        out[name] = out.get(name, 0) + 1
    return out


def killed(trace_path: Path) -> bool:
    try:
        text = trace_path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    return "SIGKILL" in text or "killed by" in text
