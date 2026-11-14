from __future__ import annotations

import json
import os
import subprocess
import time
from pathlib import Path
from typing import Any, Iterable, Optional

from .model import CheckFailure, Result


class Repo:
    """One repository driven through the public CLI."""

    def __init__(self, ctx, root: Path) -> None:
        self.ctx = ctx
        self.root = Path(root)
        self.root.mkdir(parents=True, exist_ok=True)

    # ------------------------------------------------------------- execution
    def run(self, *args: str, timeout: Optional[float] = None, env: Optional[dict] = None) -> Result:
        config = self.ctx.config
        argv = [str(config.binary)] + [str(arg) for arg in args]
        merged = config.env()
        if env:
            merged.update(env)
        start = time.monotonic()
        timed_out = False
        try:
            completed = subprocess.run(
                argv,
                cwd=str(self.root),
                env=merged,
                capture_output=True,
                text=True,
                encoding="utf-8",
                errors="replace",
                timeout=timeout or config.timeout,
            )
            code = completed.returncode
            out = completed.stdout or ""
            err = completed.stderr or ""
        except subprocess.TimeoutExpired as error:
            timed_out = True
            code = 124
            out = _as_text(error.stdout)
            err = _as_text(error.stderr) + f"\n[timed out after {timeout or config.timeout}s]"
        except OSError as error:
            code = 127
            out = ""
            err = f"cannot execute {argv[0]}: {error}"
        ms = int((time.monotonic() - start) * 1000)
        result = Result(argv=argv, code=code, out=out, err=err, ms=ms, timed_out=timed_out)
        self.ctx.transcript.append(
            {
                "scenario": self.ctx.scenario_id,
                "argv": argv,
                "cwd": str(self.root),
                "code": code,
                "ms": ms,
                "failed": code != 0,
                "out": out[:1000],
                "err": err[:1000],
            }
        )
        config.commands += 1
        return result

    def ok(self, *args: str, **kwargs) -> Result:
        result = self.run(*args, **kwargs)
        if result.code != 0:
            raise CheckFailure(
                f"{' '.join(result.argv)} failed ({result.code}): {result.err.strip()[:300]}"
            )
        return result

    # ------------------------------------------------------------- syscalls
    def run_traced(
        self,
        *args: str,
        trace_name: str,
        trace_expr: str | None = None,
        inject: str | None = None,
        timeout: float = 120.0,
    ):
        """Run under strace. Returns (Result, trace path)."""
        from . import sysprobe

        trace_path = self.ctx.scenario_dir / f"{trace_name}.trace"
        kwargs = {}
        if trace_expr:
            kwargs["trace_expr"] = trace_expr
        result = sysprobe.run(
            self.ctx.config.binary,
            [str(arg) for arg in args],
            self.root,
            self.ctx.config.env(),
            trace_path,
            inject=inject,
            timeout=timeout,
            **kwargs,
        )
        self.ctx.transcript.append(
            {
                "scenario": self.ctx.scenario_id,
                "argv": result.argv,
                "cwd": str(self.root),
                "code": result.code,
                "ms": result.ms,
                "failed": result.code != 0,
                "out": result.out[:500],
                "err": result.err[:500],
                "trace": str(trace_path),
                "inject": inject,
            }
        )
        self.ctx.config.commands += 1
        return result, trace_path

    # ----------------------------------------------------------------- files
    def path(self, rel: str | Path) -> Path:
        return self.root / str(rel)

    def write(self, rel: str, data: bytes | str, *, mkdir: bool = True) -> Path:
        target = self.path(rel)
        if mkdir:
            target.parent.mkdir(parents=True, exist_ok=True)
        if isinstance(data, str):
            target.write_text(data, encoding="utf-8", newline="")
        else:
            target.write_bytes(data)
        return target

    def read(self, rel: str) -> bytes:
        return self.path(rel).read_bytes()

    def read_text(self, rel: str) -> str:
        return self.path(rel).read_text(encoding="utf-8", errors="replace")

    def exists(self, rel: str) -> bool:
        return self.path(rel).exists()

    def remove(self, rel: str) -> None:
        target = self.path(rel)
        if target.is_dir():
            import shutil

            shutil.rmtree(target)
        elif target.exists():
            target.unlink()

    def mkdir(self, rel: str) -> None:
        self.path(rel).mkdir(parents=True, exist_ok=True)

    def worktree_files(self) -> set[str]:
        out = set()
        for path in self.root.rglob("*"):
            if not path.is_file():
                continue
            rel = path.relative_to(self.root).as_posix()
            if rel == ".metro" or rel.startswith(".metro/"):
                continue
            out.add(rel)
        return out

    def metro_files(self) -> dict[str, int]:
        out = {}
        metro = self.root / ".metro"
        if not metro.is_dir():
            return out
        for path in metro.rglob("*"):
            if path.is_file():
                out[path.relative_to(metro).as_posix()] = path.stat().st_size
        return out

    def metro_paths(self) -> set[str]:
        return set(self.metro_files())

    def has_metro_dir(self) -> bool:
        return (self.root / ".metro").is_dir()

    # --------------------------------------------------------------- staging
    def add(self, *paths: str) -> Result:
        return self.ok("add", *paths)

    def add_all(self) -> Result:
        return self.ok("add", "-A")

    def commit(self, message: str) -> Result:
        return self.ok("commit", "-m", message)

    def commit_file(self, rel: str, data: bytes | str, message: str) -> Result:
        self.write(rel, data)
        self.add(rel)
        return self.commit(message)

    # ----------------------------------------------------------------- query
    def head(self) -> Optional[str]:
        result = self.run("show", "HEAD", "--json")
        if result.code != 0:
            return None
        payload = result.json()
        return payload.get("id")

    def head_short(self) -> Optional[str]:
        head = self.head()
        if head is None:
            return None
        return head.split(":")[-1][:8]

    def log(self) -> list[dict[str, Any]]:
        result = self.ok("log", "--json")
        return result.json().get("commits", [])

    def log_oneline(self) -> list[str]:
        result = self.ok("log", "--oneline")
        return [line for line in result.out.splitlines() if line.strip()]

    def status(self) -> dict[str, Any]:
        return self.ok("status", "--json").json()

    def status_short(self) -> list[str]:
        result = self.ok("status", "--short")
        return [line for line in result.out.splitlines() if line.strip()]

    def current_id(self) -> Optional[str]:
        path = self.root / ".metro" / "current"
        if not path.is_file():
            return None
        return path.read_text(encoding="utf-8", errors="replace").strip() or None

    def line_list(self, *, all_: bool = False) -> list[dict[str, Any]]:
        args = ["--json", "line", "list"]
        if all_:
            args.append("--all")
        result = self.run(*args)
        if result.code == 0:
            try:
                payload = result.json()
                if isinstance(payload, dict) and isinstance(payload.get("lines"), list):
                    return payload["lines"]
            except CheckFailure:
                pass
        # Text fallback: take the name from the first token and fill in the
        # metadata with `line show`. Candidates are not required to print a
        # machine-readable listing for this fallback to work.
        text_args = ["line", "list"] + (["--all"] if all_ else [])
        text = self.run(*text_args)
        if text.code != 0:
            raise CheckFailure(f"line list failed: {text.code}: {text.err.strip()[:200]}")
        out = []
        for raw in text.out.splitlines():
            line = raw.strip()
            if not line:
                continue
            current = line.startswith("*")
            if current:
                line = line[1:].strip()
            name = line.split()[0]
            entry: dict[str, Any] = {"name": name, "current": current}
            try:
                meta = self.line_show(name)
            except CheckFailure:
                meta = {}
            for key in ("status", "id", "head", "parent", "parent_line"):
                if meta.get(key) is not None:
                    entry[key] = meta[key]
            out.append(entry)
        return out

    def line_names(self, *, all_: bool = False) -> list[str]:
        return [line["name"] for line in self.line_list(all_=all_)]

    def line_entry(self, name: str, *, all_: bool = True) -> Optional[dict[str, Any]]:
        for line in self.line_list(all_=all_):
            if line["name"] == name:
                return line
        return None

    def line_show(self, spec: str) -> dict[str, Any]:
        result = self.run("--json", "line", "show", spec)
        if result.code == 0:
            try:
                payload = result.json()
                if isinstance(payload, dict) and isinstance(payload.get("line"), dict):
                    return payload["line"]
            except CheckFailure:
                pass
        text = self.run("line", "show", spec)
        if text.code != 0:
            raise CheckFailure(f"line show {spec} failed: {text.code}: {text.err.strip()[:200]}")
        fields = {}
        for line in text.out.splitlines():
            if ":" not in line:
                continue
            key, value = line.split(":", 1)
            fields[key.strip()] = value.strip()
        return fields

    def line_id(self, name: str) -> str:
        entry = self.line_entry(name)
        if entry is None or "id" not in entry:
            raise CheckFailure(f"line {name!r} is not listed with a full id")
        return entry["id"]

    def line_head(self, name: str) -> Optional[str]:
        return self.line_show(name).get("head")

    def tag_list(self) -> list[dict[str, Any]]:
        result = self.run("--json", "tag")
        if result.code == 0:
            try:
                payload = result.json()
                if isinstance(payload, dict) and isinstance(payload.get("tags"), list):
                    return payload["tags"]
            except CheckFailure:
                pass
        result = self.run("tag")
        if result.code != 0:
            raise CheckFailure(f"tag list failed: {result.err.strip()[:200]}")
        out = []
        for line in result.out.splitlines():
            parts = line.split()
            if not parts:
                continue
            out.append({"name": parts[0], "head": parts[1] if len(parts) > 1 else None})
        return out

    def tag_names(self) -> list[str]:
        return [tag["name"] for tag in self.tag_list()]

    def read_or_empty(self, rel: str) -> bytes:
        try:
            return self.read(rel)
        except OSError:
            return b""

    def line_json_supported(self) -> bool:
        result = self.run("line", "list", "--json")
        if result.code != 0:
            return False
        try:
            return isinstance(result.json(), dict)
        except CheckFailure:
            return False

    # ----------------------------------------------------------- object data
    def commit_tree(self, revision: str) -> str:
        payload = self.ok("show", revision, "--json").json()
        return payload["tree"]

    def tree_entries(self, tree_id: str) -> list[dict[str, Any]]:
        return self.ok("show", tree_id, "--json").json().get("entries", [])

    def blob_bytes(self, revision: str, path: str, *, depth: int = 0) -> bytes:
        """Read a tracked blob through `show <tree>` without touching the worktree."""
        if depth > 16:
            raise CheckFailure(f"tree nesting too deep for {path}")
        tree = self.commit_tree(revision)
        parts = [part for part in path.split("/") if part]
        for index, part in enumerate(parts):
            entry = next(
                (item for item in self.tree_entries(tree) if item.get("name") == part),
                None,
            )
            if entry is None:
                raise CheckFailure(f"{path} is not in the tree")
            if index == len(parts) - 1:
                if entry.get("kind") != "blob":
                    raise CheckFailure(f"{path} is a {entry.get('kind')}, not a blob")
                result = self.ok("show", entry["id"])
                return result.out.encode("utf-8", "surrogateescape")
            tree = entry["id"]
        raise CheckFailure(f"empty path: {path!r}")

    # ----------------------------------------------------------- convenience
    def change(self, line: str, *, force: bool = False) -> Result:
        args = ["change", line] + (["--force"] if force else [])
        return self.run(*args)

    def add_line(self, name: str, *, from_: Optional[str] = None) -> Result:
        args = ["line", "add", name] + (["--from", from_] if from_ else [])
        return self.run(*args)

    def json_value(self, result: Result) -> Any:
        return result.json()


def _as_text(value) -> str:
    if value is None:
        return ""
    if isinstance(value, bytes):
        return value.decode("utf-8", "replace")
    return str(value)
