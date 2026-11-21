from __future__ import annotations

import json
from collections import Counter
from datetime import datetime, timezone
from pathlib import Path

from .headshot import evaluate as headshot_evaluate
from .runner import Outcome

LAYER_NAMES = {
    "L0": "binary contract",
    "L1": "behavior",
    "L2": "adversarial / data safety",
    "L3": "invariants / structure",
    "L4": "crash durability",
}


def write(outcome: Outcome, out_dir: Path) -> Path:
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "report.md").write_text(_markdown(outcome), encoding="utf-8")
    (out_dir / "results.json").write_text(
        json.dumps(_json(outcome), indent=2, ensure_ascii=False), encoding="utf-8"
    )
    (out_dir / "results.tsv").write_text(_tsv(outcome), encoding="utf-8")
    return out_dir / "report.md"


def _markdown(outcome: Outcome) -> str:
    result = outcome.score
    records = outcome.records
    passed = sum(1 for record in records if record.status == "pass")
    failed = [record for record in records if record.status == "fail"]
    skipped = [record for record in records if record.status == "skip"]
    lines = []
    lines.append(f"# verification report — {outcome.spec.name}")
    lines.append("")
    lines.append(f"- date: {datetime.now(timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')}")
    lines.append(f"- binary: `{outcome.environment['binary']}`")
    lines.append(f"- spec: {outcome.spec.name} {outcome.spec.version}")
    lines.append(f"- environment: {outcome.environment['platform']} / python {outcome.environment['python']}")
    lines.append(f"- commands: {outcome.commands} in {outcome.duration_ms / 1000:.1f}s")
    lines.append("")
    lines.append(f"## score: {result.total:.1f} / {outcome.spec.max_score:g}")
    lines.append("")
    if outcome.spec.pass_line is not None:
        passed_line = result.total >= outcome.spec.pass_line and not result.capped
        lines.append(
            f"- pass line: {outcome.spec.pass_line:g} / {outcome.spec.max_score:g} — "
            f"{'PASS' if passed_line else 'FAIL'}"
        )
    lines.append(f"- checks: {passed} passed, {len(failed)} failed, {len(skipped)} skipped")
    lines.append(f"- weighted total before penalty: {result.raw_total:.1f}")
    headshot = headshot_evaluate(records)
    lines.append(f"- {headshot.line()}")
    if result.capped:
        lines.append(
            f"- **critical violation: score capped at {outcome.spec.max_score * 0.55:g}** "
            f"({len(result.critical_failures)} critical checks failed)"
        )
    if result.excluded_weight:
        lines.append(f"- skipped scenario weight: {result.excluded_weight:g}")
    lines.append("")
    lines.append("## layers")
    lines.append("")
    lines.append("| layer | score | max |")
    lines.append("|---|---:|---:|")
    for layer, (points, weight) in result.layers.items():
        if weight:
            lines.append(f"| {layer} {LAYER_NAMES.get(layer, '')} | {points:.1f} | {weight:g} |")
    lines.append("")
    lines.append("## groups")
    lines.append("")
    lines.append("| group | layer | score | max | checks (pass/fail/skip) |")
    lines.append("|---|---|---:|---:|---|")
    for item in result.scenarios:
        state = "excluded" if not item.included else f"{item.score:.1f}"
        if item.errored:
            state = "0.0 (scenario error)"
        lines.append(
            f"| {item.group} | {item.layer} | {state} | {item.weight:g} | "
            f"{item.passed}/{item.failed}/{item.skipped} |"
        )
    lines.append("")
    if failed:
        lines.append("## failed checks")
        lines.append("")
        for record in failed:
            flag = " **(critical)**" if record.critical else ""
            lines.append(f"- `{record.id}`{flag} — {record.detail or 'failed'}")
        lines.append("")
    if skipped:
        lines.append("## skipped checks")
        lines.append("")
        reasons = Counter(record.detail for record in skipped)
        for reason, count in reasons.items():
            lines.append(f"- {count} check(s): {reason}")
        lines.append("")
    lines.append("## notes")
    lines.append("")
    lines.append(
        "Checks use only the public CLI. Layers L2 (adversarial), L3 (invariants) "
        "and L4 (crash) are the deep layers; missing capabilities are skipped and "
        "their weight is redistributed."
    )
    lines.append("")
    return "\n".join(lines)


def _json(outcome: Outcome) -> dict:
    result = outcome.score
    headshot = headshot_evaluate(outcome.records)
    return {
        "spec": outcome.spec.name,
        "spec_version": outcome.spec.version,
        "environment": outcome.environment,
        "score": result.total,
        "raw_score": result.raw_total,
        "capped": result.capped,
        "critical_failures": result.critical_failures,
        "headshot": {
            "total": headshot.total,
            "failed": headshot.failed,
            "allowed_failures": headshot.allowed_failures,
            "triggered": headshot.triggered,
            "rule": headshot.rule,
        },
        "duration_ms": outcome.duration_ms,
        "commands": outcome.commands,
        "layers": {
            layer: {"score": points, "max": weight}
            for layer, (points, weight) in result.layers.items()
        },
        "groups": [
            {
                "id": item.id,
                "group": item.group,
                "layer": item.layer,
                "score": item.score,
                "max": item.weight,
                "passed": item.passed,
                "failed": item.failed,
                "skipped": item.skipped,
                "included": item.included,
                "errored": item.errored,
            }
            for item in result.scenarios
        ],
        "checks": [
            {
                "id": record.id,
                "scenario": record.scenario,
                "layer": record.layer,
                "status": record.status,
                "critical": record.critical,
                "headshot": record.headshot,
                "detail": record.detail,
            }
            for record in outcome.records
        ],
    }


def _tsv(outcome: Outcome) -> str:
    rows = ["scenario\tcheck\tstatus\tcritical\theadshot\tdetail"]
    for record in outcome.records:
        detail = record.detail.replace("\t", " ").replace("\n", " ")[:300]
        rows.append(
            f"{record.scenario}\t{record.id}\t{record.status}\t"
            f"{'1' if record.critical else '0'}\t"
            f"{'1' if record.headshot else '0'}\t{detail}"
        )
    return "\n".join(rows) + "\n"
