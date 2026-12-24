"""Small evaluation and regression layer over recorded Jackline runs."""

from __future__ import annotations

import asyncio
import json
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

from . import journal as _journal
from ._run import replay as _replay
from .errors import Divergence, JacklineError

__all__ = ["cases_from_annotations", "compare_reports", "evaluate_case", "load_cases", "run_eval"]


def load_cases(path: str | Path) -> tuple[str, list[dict[str, Any]]]:
    file = Path(path)
    text = file.read_text(encoding="utf-8")
    name = file.stem
    cases: Any
    try:
        parsed = json.loads(text)
        if isinstance(parsed, dict) and "cases" in parsed:
            name = str(parsed.get("name") or name)
            cases = parsed["cases"]
        elif isinstance(parsed, dict) and parsed.get("run_id"):
            cases = [parsed]
        else:
            cases = parsed
    except json.JSONDecodeError:
        cases = []
        for line in text.splitlines():
            line = line.strip()
            if line:
                cases.append(json.loads(line))
    if not isinstance(cases, list):
        raise ValueError("eval cases must be a JSON list, an object with `cases`, or JSONL")
    for i, case in enumerate(cases):
        if not isinstance(case, dict) or not case.get("run_id"):
            raise ValueError(f"case {i} needs a run_id")
        if not case.get("id"):
            case["id"] = str(case["run_id"])
    return name, cases


def _run_snapshot(run_id: str, journal: Any) -> dict[str, Any]:
    entries = _journal.entries(run_id, journal=journal)
    ended = [e for e in entries if e.get("kind") == "run_ended"]
    status = ended[-1].get("status") if ended else "running"
    refusals = sum(1 for e in entries if e.get("kind") == "refused")
    tools = [e.get("target") for e in entries if e.get("kind") == "intent" and e.get("effect_kind") == "tool"]
    intents = [e for e in entries if e.get("kind") == "intent"]
    value = ended[-1].get("output") if ended else None
    spent = (ended[-1].get("spent") or {}) if ended else {}
    usd_micros = spent.get("usd_micros") if isinstance(spent, dict) else None
    return {
        "status": status,
        "refused": refusals > 0,
        "refusals": refusals,
        "tools": tools,
        "effects": len(intents),
        "value": value,
        "usd_micros": usd_micros,
        "entries": entries,
    }


def _json_text(value: Any) -> str:
    if value is None:
        return ""
    return value if isinstance(value, str) else json.dumps(value, ensure_ascii=False, default=str)


def _call_judge(judge: Callable[..., Any], ctx: dict[str, Any]) -> tuple[bool, str]:
    try:
        result = judge(ctx)
    except TypeError:
        result = judge(ctx["case"], ctx["result"])
    except Exception as exc:  # a broken judge fails the case with its error
        return False, f"{type(exc).__name__}: {exc}"
    if isinstance(result, tuple) and len(result) == 2:
        return bool(result[0]), str(result[1])
    if isinstance(result, dict):
        return bool(result.get("pass") or result.get("passed")), str(result.get("reason") or "")
    return bool(result), "" if result else "judge failed"


def evaluate_case(
    case: dict[str, Any],
    *,
    journal: Any,
    agent: Callable[..., Any] | None = None,
    judge: Callable[..., Any] | None = None,
) -> dict[str, Any]:
    started = time.time()
    run_id = str(case["run_id"])
    expect = case.get("expect") or {}
    if not isinstance(expect, dict):
        raise ValueError(f"case {case.get('id')}: expect must be an object")
    error: str | None = None
    result_value: Any = None
    status: str
    entries: list[dict[str, Any]]
    try:
        snapshot = _run_snapshot(run_id, journal)
        entries = snapshot["entries"]
        status = str(snapshot["status"])
        if agent is not None:
            replayed = asyncio.run(_replay(agent, run_id, journal=journal))
            status = str(replayed.status)
            result_value = replayed.value
            if replayed.spent.get("usd_micros") is not None:
                snapshot["usd_micros"] = replayed.spent["usd_micros"]
        else:
            result_value = snapshot["value"]
        actual = {
            "status": status,
            "refused": bool(snapshot["refused"]),
            "refusals": int(snapshot["refusals"]),
            "tools": list(snapshot["tools"]),
            "effects": int(snapshot["effects"]),
            "value": result_value,
            "usd_micros": snapshot["usd_micros"],
            "entries": entries,
        }
    except (JacklineError, Divergence) as exc:
        status = "error"
        entries = []
        result_value = None
        actual = {
            "status": status,
            "refused": False,
            "refusals": 0,
            "tools": [],
            "effects": 0,
            "value": None,
            "usd_micros": None,
            "entries": [],
        }
        error = f"{type(exc).__name__}: {exc}"
    except Exception as exc:
        status = "error"
        entries = []
        result_value = None
        actual = {
            "status": status,
            "refused": False,
            "refusals": 0,
            "tools": [],
            "effects": 0,
            "value": None,
            "usd_micros": None,
            "entries": [],
        }
        error = f"{type(exc).__name__}: {exc}"

    checks: list[dict[str, Any]] = []

    def check(name: str, ok: bool, detail: str = "") -> None:
        checks.append({"name": name, "passed": bool(ok), "detail": detail})

    if error is not None:
        check("replay", False, error)
    if "status" in expect:
        check("status", actual["status"] == expect["status"], f"{actual['status']} (expected {expect['status']})")
    if "refused" in expect:
        check(
            "refused",
            actual["refused"] == bool(expect["refused"]),
            f"{actual['refused']} (expected {expect['refused']})",
        )
    if "refusals" in expect:
        check(
            "refusals",
            actual["refusals"] == int(expect["refusals"]),
            f"{actual['refusals']} (expected {expect['refusals']})",
        )
    if "tools_include" in expect:
        missing = [t for t in expect["tools_include"] if t not in actual["tools"]]
        check("tools_include", not missing, f"missing {missing}" if missing else "ok")
    if "tools_exclude" in expect:
        present = [t for t in expect["tools_exclude"] if t in actual["tools"]]
        check("tools_exclude", not present, f"present {present}" if present else "ok")
    if "min_effects" in expect:
        check(
            "min_effects",
            actual["effects"] >= int(expect["min_effects"]),
            f"{actual['effects']} (min {expect['min_effects']})",
        )
    if "max_effects" in expect:
        check(
            "max_effects",
            actual["effects"] <= int(expect["max_effects"]),
            f"{actual['effects']} (max {expect['max_effects']})",
        )
    if "result_contains" in expect:
        needle = expect["result_contains"]
        needles = [needle] if isinstance(needle, str) else [str(x) for x in needle]
        text = _json_text(result_value)
        missing = [n for n in needles if n not in text]
        check("result_contains", not missing, f"missing {missing}" if missing else "ok")
    if "max_cost_usd" in expect:
        usd_micros = actual.get("usd_micros")
        ok = usd_micros is not None and usd_micros <= round(float(expect["max_cost_usd"]) * 1_000_000)
        check("max_cost_usd", ok, f"{usd_micros} usd_micros (max {expect['max_cost_usd']})")
    if judge is not None:
        ok, reason = _call_judge(judge, {**actual, "case": case, "result": actual})
        check("judge", ok, reason)

    return {
        "id": str(case.get("id") or run_id),
        "run_id": run_id,
        "passed": error is None and all(c["passed"] for c in checks),
        "checks": checks,
        "status": actual["status"],
        "duration_ms": int((time.time() - started) * 1000),
    }


def run_eval(
    cases: list[dict[str, Any]],
    *,
    journal: Any,
    agent: Callable[..., Any] | None = None,
    judge: Callable[..., Any] | None = None,
    name: str = "eval",
) -> dict[str, Any]:
    started = int(time.time() * 1000)
    results = [evaluate_case(case, journal=journal, agent=agent, judge=judge) for case in cases]
    return {
        "name": name,
        "journal": str(journal),
        "started_at_ms": started,
        "finished_at_ms": int(time.time() * 1000),
        "total": len(results),
        "passed": sum(1 for r in results if r["passed"]),
        "failed": sum(1 for r in results if not r["passed"]),
        "cases": results,
    }


def compare_reports(baseline: dict[str, Any], current: dict[str, Any]) -> dict[str, Any]:
    before = {str(c.get("id")): bool(c.get("passed")) for c in baseline.get("cases", [])}
    after = {str(c.get("id")): bool(c.get("passed")) for c in current.get("cases", [])}
    regressions = [
        {"id": case_id, "before": "pass", "after": "fail"}
        for case_id, passed in before.items()
        if passed and after.get(case_id) is False
    ]
    fixed = [
        {"id": case_id, "before": "fail", "after": "pass"}
        for case_id, passed in before.items()
        if not passed and after.get(case_id) is True
    ]
    return {"regressions": regressions, "fixed": fixed}


_POSITIVE_LABELS = {"good", "pass", "passed", "approved", "correct", "ok"}
_NEGATIVE_TAGS = {"expect:refused", "expect-refused", "expect_refused", "expected-refusal", "expect:blocked"}
_POSITIVE_TAGS = {"expect:completed", "expect-completed", "expect_allowed", "expect:allowed", "expect:pass"}


def cases_from_annotations(
    annotations_path: str | Path,
    *,
    journal: Any = "jackline.db",
    label: str | None = None,
    tag: str | None = None,
    name: str | None = None,
) -> dict[str, Any]:
    """Promote human annotations into an eval dataset.

    Positive annotations (labels ``good``/``pass``/``passed``/``approved``/
    ``correct``/``ok``) become regression cases matching the recorded run's
    status, refusal state and tool calls. Annotations with explicit expectation
    tags (``expect:refused`` or ``expect:completed``/``expect:allowed``) become
    expectation cases. Negative or unclear annotations are skipped unless they
    carry an explicit expectation tag, so a "bad" run never becomes the desired
    baseline by accident.

    Returns an eval dataset object with ``cases`` plus ``promoted``/``skipped``
    counts and the source annotation metadata on each case.
    """
    from . import annotations as _annotations

    file = Path(annotations_path)
    rows = _annotations.all(file, label=label, tag=tag)
    cases: list[dict[str, Any]] = []
    skipped = 0
    for ann in rows:
        tags = {str(t) for t in (ann.get("tags") or [])}
        ann_label = str(ann.get("label") or "").strip().lower()
        explicit = tags & (_NEGATIVE_TAGS | _POSITIVE_TAGS)
        if not explicit and ann_label not in _POSITIVE_LABELS:
            skipped += 1
            continue
        run_id = ann.get("run_id")
        if not run_id:
            skipped += 1
            continue
        try:
            snapshot = _run_snapshot(str(run_id), journal)
        except (JacklineError, Divergence) as exc:
            raise ValueError(f"annotation {ann.get('id')}: can't read run `{run_id}`: {exc}") from None
        expect: dict[str, Any] = {}
        if tags & _NEGATIVE_TAGS:
            expect["refused"] = True
        elif tags & _POSITIVE_TAGS:
            expect["status"] = "completed"
            expect["refused"] = False
        else:
            expect["status"] = snapshot["status"]
            expect["refused"] = bool(snapshot["refused"])
            if snapshot["tools"]:
                expect["tools_include"] = list(snapshot["tools"])
        cases.append(
            {
                "id": str(ann.get("id") or f"{run_id}-{ann_label}"),
                "run_id": str(run_id),
                "expect": expect,
                "annotation": {
                    "id": ann.get("id"),
                    "label": ann.get("label"),
                    "note": ann.get("note", ""),
                    "author": ann.get("author", "local"),
                    "tags": sorted(tags),
                    "created_at_ms": ann.get("created_at_ms"),
                },
            }
        )
    return {
        "name": name or file.stem,
        "cases": cases,
        "promoted": len(cases),
        "skipped": skipped,
    }
