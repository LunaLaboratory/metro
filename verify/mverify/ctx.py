from __future__ import annotations

import os
import platform
import shutil
import subprocess
import time
from pathlib import Path
from typing import Any, Optional

from .model import CheckFailure, Result


class Config:
    def __init__(
        self,
        binary: Path,
        workdir: Path,
        *,
        timeout: float = 30.0,
        keep: bool = True,
    ) -> None:
        self.binary = Path(binary)
        self.workdir = Path(workdir)
        self.timeout = timeout
        self.keep = keep
        self.home = self.workdir / "home"
        self.tmp = self.workdir / "tmp"
        self.home.mkdir(parents=True, exist_ok=True)
        self.tmp.mkdir(parents=True, exist_ok=True)
        self.transcript_path = self.workdir / "transcript.jsonl"
        self._capabilities: dict[str, bool] = {}
        self.commands = 0

    def env(self) -> dict[str, str]:
        env = dict(os.environ)
        for key in (
            "METRO_LINE",
            "METRO_PROFILE",
            "METRO_WORKERS",
            "METRO_PACK_WORKERS",
            "METRO_CHECKOUT_WORKERS",
            "METRO_BIN",
        ):
            env.pop(key, None)
        env.update(
            {
                "METRO_USER_NAME": "verify",
                "METRO_USER_EMAIL": "verify@example.com",
                "LC_ALL": "C",
                "LANG": "C",
                "TZ": "UTC",
                "NO_COLOR": "1",
                "HOME": str(self.home),
                "TMPDIR": str(self.tmp),
                "TEMP": str(self.tmp),
                "TMP": str(self.tmp),
            }
        )
        return env

    def capability(self, name: str, probe) -> bool:
        if name not in self._capabilities:
            try:
                self._capabilities[name] = bool(probe())
            except Exception:
                self._capabilities[name] = False
        return self._capabilities[name]


class Ctx:
    """Records checks for one scenario and runs commands with diagnostics."""

    def __init__(self, config: Config, scenario_id: str, layer: str, group: str) -> None:
        self.config = config
        self.scenario_id = scenario_id
        self.layer = layer
        self.group = group
        self.records = []
        self.repos: dict[str, Any] = {}
        self.transcript: list[dict[str, Any]] = []
        self.errored = False
        self.error = ""
        self._seen: set[str] = set()
        self.scenario_dir = config.workdir / "scenarios" / scenario_id
        self.scenario_dir.mkdir(parents=True, exist_ok=True)
        self.diagnostics_dir = config.workdir / "diagnostics" / scenario_id

    # ---------------------------------------------------------------- checks
    def check(
        self,
        check_id: str,
        condition: bool,
        detail: str = "",
        *,
        critical: bool = False,
        headshot: bool = False,
    ) -> bool:
        if check_id in self._seen:
            raise ValueError(f"duplicate check id in {self.scenario_id}: {check_id}")
        self._seen.add(check_id)
        status = "pass" if condition else "fail"
        from .model import CheckRecord

        if not condition:
            self._save_diagnostic(check_id, detail)
        self.records.append(
            CheckRecord(
                id=check_id,
                scenario=self.scenario_id,
                layer=self.layer,
                status=status,
                detail="" if condition else detail,
                critical=critical,
                headshot=headshot,
            )
        )
        return condition

    def skip(self, check_id: str, reason: str, *, headshot: bool = False) -> None:
        if check_id in self._seen:
            raise ValueError(f"duplicate check id in {self.scenario_id}: {check_id}")
        self._seen.add(check_id)
        from .model import CheckRecord

        self.records.append(
            CheckRecord(
                id=check_id,
                scenario=self.scenario_id,
                layer=self.layer,
                status="skip",
                detail=reason,
                headshot=headshot,
            )
        )

    def eq(
        self,
        check_id: str,
        actual: Any,
        expected: Any,
        *,
        critical: bool = False,
        headshot: bool = False,
    ) -> bool:
        return self.check(
            check_id,
            actual == expected,
            f"expected {expected!r}, got {actual!r}",
            critical=critical,
            headshot=headshot,
        )

    def ne(self, check_id: str, actual: Any, unexpected: Any, *, headshot: bool = False) -> bool:
        return self.check(
            check_id,
            actual != unexpected,
            f"did not expect {unexpected!r}",
            headshot=headshot,
        )

    def ok(
        self,
        check_id: str,
        result: Result,
        *,
        critical: bool = False,
        headshot: bool = False,
    ) -> bool:
        return self.check(
            check_id,
            result.code == 0,
            f"{fmt(result)}: expected exit 0, got {result.code}"
            + (f" (timeout)" if result.timed_out else ""),
            critical=critical,
            headshot=headshot,
        )

    def bad(
        self,
        check_id: str,
        result: Result,
        *,
        critical: bool = False,
        headshot: bool = False,
    ) -> bool:
        return self.check(
            check_id,
            result.code != 0,
            f"{fmt(result)}: expected non-zero exit, got 0",
            critical=critical,
            headshot=headshot,
        )

    def contains(
        self, check_id: str, text: str, needle: str, *, headshot: bool = False
    ) -> bool:
        return self.check(
            check_id,
            needle in text,
            f"output does not contain {needle!r}: {text[:300]!r}",
            headshot=headshot,
        )

    def not_contains(
        self, check_id: str, text: str, needle: str, *, headshot: bool = False
    ) -> bool:
        return self.check(
            check_id,
            needle not in text,
            f"output unexpectedly contains {needle!r}: {text[:300]!r}",
            headshot=headshot,
        )

    def file(
        self, check_id: str, path: Path, expected: bytes | str, *, headshot: bool = False
    ) -> bool:
        want = expected.encode() if isinstance(expected, str) else expected
        try:
            got = Path(path).read_bytes()
        except OSError as error:
            return self.check(check_id, False, f"cannot read {path}: {error}", headshot=headshot)
        return self.check(
            check_id,
            got == want,
            f"{path}: expected {want[:120]!r}, got {got[:120]!r}",
            headshot=headshot,
        )

    def missing(self, check_id: str, path: Path, *, headshot: bool = False) -> bool:
        return self.check(
            check_id,
            not Path(path).exists(),
            f"{path} unexpectedly exists",
            headshot=headshot,
        )

    def exists(self, check_id: str, path: Path, *, headshot: bool = False) -> bool:
        return self.check(
            check_id, Path(path).exists(), f"{path} is missing", headshot=headshot
        )

    # ------------------------------------------------------------ diagnostics
    def _save_diagnostic(self, check_id: str, detail: str) -> None:
        import json

        self.diagnostics_dir.mkdir(parents=True, exist_ok=True)
        safe = "".join(ch if ch.isalnum() or ch in "-_." else "_" for ch in check_id)[:120]
        payload = {
            "check": check_id,
            "scenario": self.scenario_id,
            "detail": detail,
            "commands": [entry for entry in self.transcript if entry.get("failed")],
        }
        try:
            (self.diagnostics_dir / f"{safe}.json").write_text(
                json.dumps(payload, indent=2), encoding="utf-8"
            )
        except OSError:
            pass

    # ------------------------------------------------------------------ repos
    def repo(self, name: str = "repo", *, init: bool = True, files: Optional[dict] = None):
        from .metro import Repo

        if name in self.repos:
            return self.repos[name]
        root = self.scenario_dir / name
        repo = Repo(self, root)
        self.repos[name] = repo
        if init:
            result = repo.run("init")
            if result.code != 0:
                self.errored = True
                self.error = f"init failed: {fmt(result)}"
            if files:
                for rel, data in files.items():
                    repo.write(rel, data)
        return repo

    def new_repo(self, name: str):
        return self.repo(name, init=True)

    # ------------------------------------------------------------ capabilities
    def has_gc(self) -> bool:
        return self.config.capability("gc", lambda: self.repo("cap").run("gc", "--dry-run").code == 0)

    def has_fsck_all(self) -> bool:
        return self.config.capability(
            "fsck-all",
            lambda: self.repo("cap").run("fsck", "--all-lines").code == 0,
        )

    def has_strace(self) -> bool:
        return (
            platform.system() == "Linux"
            and shutil.which("strace") is not None
            and self.config.capability("strace", self._probe_strace)
        )

    def _probe_strace(self) -> bool:
        try:
            completed = subprocess.run(
                ["strace", "-o", "/dev/null", "-e", "trace=exit_group", "/bin/true"],
                timeout=10,
                capture_output=True,
            )
        except (OSError, subprocess.SubprocessError):
            return False
        return completed.returncode == 0


def fmt(result: Result) -> str:
    command = " ".join(result.argv)
    return f"`{command}`"
