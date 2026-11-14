from __future__ import annotations

from dataclasses import dataclass, field
from typing import Iterable

from .model import CheckRecord, Spec

CRITICAL_CAP = 55.0


@dataclass
class ScenarioScore:
    id: str
    layer: str
    group: str
    weight: float
    passed: int = 0
    failed: int = 0
    skipped: int = 0
    score: float = 0.0
    included: bool = True
    errored: bool = False

    @property
    def executed(self) -> int:
        return self.passed + self.failed


@dataclass
class Score:
    total: float
    raw_total: float
    layers: dict[str, tuple[float, float]]
    scenarios: list[ScenarioScore]
    critical_failures: list[str] = field(default_factory=list)
    capped: bool = False
    excluded_weight: float = 0.0


def score(spec: Spec, records: Iterable[CheckRecord], *, critical_cap: float | None = None) -> Score:
    records = list(records)
    cap = spec.max_score * 0.55 if critical_cap is None else critical_cap
    by_scenario: dict[str, list[CheckRecord]] = {}
    for record in records:
        by_scenario.setdefault(record.scenario, []).append(record)

    scenarios: list[ScenarioScore] = []
    critical_failures: list[str] = []
    for definition in spec.scenarios:
        item = ScenarioScore(
            id=definition.id,
            layer=definition.layer,
            group=definition.group,
            weight=definition.weight,
        )
        errored = False
        for record in by_scenario.get(definition.id, []):
            if record.status == "pass":
                item.passed += 1
            elif record.status == "fail":
                item.failed += 1
                if record.critical:
                    critical_failures.append(record.id)
                if record.id.endswith(".error"):
                    errored = True
            else:
                item.skipped += 1
        item.errored = errored
        if errored:
            # A scenario that could not run is a total loss for its weight: the
            # partially recorded checks must not inflate the score.
            item.included = True
            item.score = 0.0
        elif item.executed == 0:
            item.included = False
            item.score = 0.0
        else:
            item.score = item.weight * item.passed / item.executed
        scenarios.append(item)

    included = [item for item in scenarios if item.included]
    total_weight = sum(item.weight for item in included)
    raw = (
        spec.max_score * sum(item.score for item in included) / total_weight
        if total_weight
        else 0.0
    )

    layers: dict[str, tuple[float, float]] = {}
    for layer in ("L0", "L1", "L2", "L3", "L4"):
        layer_items = [item for item in scenarios if item.layer == layer]
        layer_weight = sum(item.weight for item in layer_items)
        layer_score = sum(item.score for item in layer_items)
        layers[layer] = (layer_score, layer_weight)

    capped = bool(critical_failures) and raw > cap
    total = min(raw, cap) if critical_failures else raw
    excluded = sum(item.weight for item in scenarios if not item.included)
    return Score(
        total=round(total, 2),
        raw_total=round(raw, 2),
        layers=layers,
        scenarios=scenarios,
        critical_failures=critical_failures,
        capped=capped,
        excluded_weight=excluded,
    )
