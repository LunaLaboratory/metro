from __future__ import annotations

import json
from dataclasses import dataclass, field
from typing import Any, Callable, Optional


class CheckFailure(Exception):
    """Raised internally when a check cannot be evaluated."""


@dataclass
class Result:
    """One CLI invocation."""

    argv: list[str]
    code: int
    out: str
    err: str
    ms: int
    timed_out: bool = False

    @property
    def combined(self) -> str:
        return self.out + self.err

    def json(self) -> Any:
        text = self.out.strip()
        if not text:
            raise CheckFailure("no stdout to parse as JSON")
        try:
            return json.loads(text)
        except json.JSONDecodeError as error:
            raise CheckFailure(f"stdout is not JSON: {error}: {text[:200]}") from error

    def summary(self) -> dict[str, Any]:
        return {
            "argv": self.argv,
            "code": self.code,
            "ms": self.ms,
            "timed_out": self.timed_out,
            "out": self.out[:2000],
            "err": self.err[:2000],
        }


@dataclass
class CheckRecord:
    id: str
    scenario: str
    layer: str
    status: str  # pass | fail | skip
    detail: str = ""
    critical: bool = False
    headshot: bool = False
    duration_ms: int = 0


@dataclass
class Scenario:
    id: str
    group: str
    layer: str
    weight: float
    description: str
    fn: Callable[["Ctx"], None]
    requires: tuple[str, ...] = ()


@dataclass
class Spec:
    name: str
    version: str
    description: str
    scenarios: list[Scenario] = field(default_factory=list)
    max_score: float = 100.0
    pass_line: float | None = None

    def scenario(
        self,
        scenario_id: str,
        *,
        layer: str,
        weight: float,
        group: Optional[str] = None,
        description: str = "",
        requires: tuple[str, ...] = (),
    ):
        def register(fn: Callable[["Ctx"], None]) -> Callable[["Ctx"], None]:
            for existing in self.scenarios:
                if existing.id == scenario_id:
                    raise ValueError(f"duplicate scenario id: {scenario_id}")
            self.scenarios.append(
                Scenario(
                    id=scenario_id,
                    group=group or scenario_id,
                    layer=layer,
                    weight=weight,
                    description=description,
                    fn=fn,
                    requires=requires,
                )
            )
            return fn

        return register

    def by_id(self) -> dict[str, Scenario]:
        return {scenario.id: scenario for scenario in self.scenarios}
