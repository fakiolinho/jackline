"""pytest integration: run Jackline eval gates as tests.

The plugin is registered automatically when Jackline is installed. Use the
``jackline_gate`` fixture to run a dataset/case list through the same
eval/regression gate as the CLI and fail the pytest test when the gate fails::

    def test_agent_evals(jackline_gate):
        report = jackline_gate("cases.json", journal="runs.db", min_pass_rate=0.95)
        assert report["gate"]["ok"]
"""

from __future__ import annotations

import json
from pathlib import Path
from typing import Any

import pytest

from . import evals as _evals

__all__ = ["jackline_gate"]


def _gate_impl(
    cases: Any,
    *,
    journal: Any = "jackline.db",
    name: str | None = None,
    agent: Any = None,
    judge: Any = None,
    judge_model: Any = None,
    preset: str | None = None,
    baseline: Any = None,
    min_pass_rate: float = 1.0,
    max_regressions: int | None = None,
    out: str | Path | None = None,
    raise_on_failure: bool = True,
) -> dict[str, Any]:
    if not 0.0 <= float(min_pass_rate) <= 1.0:
        raise ValueError("min_pass_rate must be between 0 and 1")
    if judge is not None and judge_model is not None:
        raise ValueError("pass either judge or judge_model, not both")
    if isinstance(cases, (str, Path)):
        try:
            dataset = _evals.load_dataset(cases)
            case_list = dataset["cases"]
            dataset_name = dataset["name"]
        except (OSError, ValueError, json.JSONDecodeError) as exc:
            raise ValueError(f"can't read eval cases `{cases}`: {exc}") from None
        name = name or dataset_name
    elif isinstance(cases, list):
        case_list = cases
    else:
        raise ValueError("cases must be a dataset path or a list of case objects")
    if judge_model is not None:
        judge = _evals.llm_judge(judge_model, "", preset=preset)
    elif preset is not None:
        raise ValueError("preset requires judge_model")
    if max_regressions is None:
        max_regressions = 0
    report = _evals.run_eval(case_list, journal=journal, agent=agent, judge=judge, name=name or "pytest")
    if baseline is not None:
        if isinstance(baseline, (str, Path)):
            try:
                baseline_report = json.loads(Path(baseline).read_text(encoding="utf-8"))
            except (OSError, json.JSONDecodeError) as exc:
                raise ValueError(f"can't read baseline `{baseline}`: {exc}") from None
        else:
            baseline_report = baseline
        comparison = _evals.compare_reports(baseline_report, report)
        report["comparison"] = comparison
        regressions = len(comparison.get("regressions", []))
    else:
        regressions = 0
    total = int(report.get("total", 0))
    pass_rate = (float(report.get("passed", 0)) / total) if total else 0.0
    checks = [
        {
            "name": "pass_rate",
            "ok": pass_rate >= float(min_pass_rate),
            "pass_rate": pass_rate,
            "min": float(min_pass_rate),
        },
        {
            "name": "regressions",
            "ok": regressions <= max_regressions,
            "regressions": regressions,
            "max": max_regressions,
        },
    ]
    report["gate"] = {
        "type": "jackline-eval-gate/1",
        "ok": all(c["ok"] for c in checks),
        "checks": checks,
        "pass_rate": pass_rate,
        "min_pass_rate": float(min_pass_rate),
        "regressions": regressions,
    }
    if out is not None:
        Path(out).write_text(json.dumps(report, indent=2, ensure_ascii=False, default=str) + "\n", encoding="utf-8")
    if raise_on_failure and not report["gate"]["ok"]:
        failed = [str(c.get("id")) for c in report.get("cases", []) if not c.get("passed")]
        pytest.fail(
            f"Jackline eval gate failed: {report.get('passed', 0)}/{total} passed "
            f"(pass_rate={pass_rate:.3f}, min={min_pass_rate}, regressions={regressions}); failed cases: {failed}"
        )
    return report


@pytest.fixture
def jackline_gate():
    """Fixture returning ``gate(cases, **options)``; fails the test if the gate does not pass."""

    def gate(cases: Any, **options: Any) -> dict[str, Any]:
        return _gate_impl(cases, **options)

    return gate
