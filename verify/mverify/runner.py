from __future__ import annotations

import importlib
import json
import platform
import sys
import time
import traceback
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable, Optional

from .ctx import Config, Ctx
from .model import CheckRecord, Spec
from .scoring import Score, score

SPEC_MODULES = {
    "v0.1-base": "specs.v0_1_base",
    "v0.2-line": "specs.v0_2_line",
    "v0.2-line-extreme": "specs.v0_2_line_extreme",
    "v0.2.5-signing": "specs.v0_2_5_signing",
    "v0.3-storage": "specs.v0_3_storage",
    "v0.3-merge": "specs.v0_3_merge",
    "v0.3-remote": "specs.v0_3_remote",
    "v0.3-reset": "specs.v0_3_reset",
    "v0.3-view": "specs.v0_3_view",
    "v0.3-package": "specs.v0_3_package",
    "v0.3-addon": "specs.v0_3_addon",
    "v0.3-official": "specs.v0_3_official",
}


@dataclass
class Outcome:
    spec: Spec
    records: list[CheckRecord]
    score: Score
    duration_ms: int
    commands: int
    config: Config
    environment: dict


def load_spec(name: str) -> Spec:
    if name not in SPEC_MODULES:
        raise SystemExit(
            f"unknown spec: {name} (known: {', '.join(sorted(SPEC_MODULES))})"
        )
    root = Path(__file__).resolve().parent.parent
    if str(root) not in sys.path:
        sys.path.insert(0, str(root))
    module = importlib.import_module(SPEC_MODULES[name])
    return module.SPEC


def run(
    spec: Spec,
    binary: Path,
    workdir: Path,
    *,
    only: Optional[str] = None,
    timeout: float = 30.0,
) -> Outcome:
    import shutil

    workdir = Path(workdir)
    workdir.mkdir(parents=True, exist_ok=True)
    work = workdir / "work"
    if work.exists():
        shutil.rmtree(work)
    config = Config(binary, work, timeout=timeout)
    started = time.monotonic()
    records: list[CheckRecord] = []

    scenarios = [
        item for item in spec.scenarios if only is None or only in item.id or only in item.group
    ]
    if not scenarios:
        raise SystemExit(f"no scenario matches --only {only!r}")

    with open(config.transcript_path, "w", encoding="utf-8") as transcript:
        for definition in scenarios:
            ctx = Ctx(config, definition.id, definition.layer, definition.group)
            reason = _missing_capability(ctx, definition.requires)
            if reason:
                ctx.skip(f"{definition.id}.skipped", reason)
            else:
                try:
                    definition.fn(ctx)
                except Exception:  # noqa: BLE001 - a broken scenario must not stop the run
                    ctx.errored = True
                    detail = traceback.format_exc()
                    ctx.records.append(
                        CheckRecord(
                            id=f"{definition.id}.error",
                            scenario=definition.id,
                            layer=definition.layer,
                            status="fail",
                            detail=detail,
                            critical=False,
                        )
                    )
            for entry in ctx.transcript:
                transcript.write(json.dumps(entry, ensure_ascii=False) + "\n")
            records.extend(ctx.records)

    duration = int((time.monotonic() - started) * 1000)
    result = score(spec, records)
    environment = {
        "python": sys.version.split()[0],
        "platform": platform.platform(),
        "machine": platform.machine(),
        "binary": str(binary),
        "spec": spec.name,
        "spec_version": spec.version,
    }
    return Outcome(
        spec=spec,
        records=records,
        score=result,
        duration_ms=duration,
        commands=config.commands,
        config=config,
        environment=environment,
    )


def _missing_capability(ctx: Ctx, requires: Iterable[str]) -> Optional[str]:
    for name in requires:
        if name == "strace":
            if not ctx.has_strace():
                return "strace is not available on this platform"
        elif name == "gc":
            if not ctx.has_gc():
                return "gc is not supported by this binary (pre-v0.3 baseline)"
        elif name == "fsck-all":
            if not ctx.has_fsck_all():
                return "fsck --all-lines is not supported by this binary"
        else:
            raise ValueError(f"unknown capability: {name}")
    return None
