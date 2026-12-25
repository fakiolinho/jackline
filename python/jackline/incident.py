"""Incident → annotation → eval dataset → policy simulation loop.

Turns one recorded incident into a review bundle by combining the existing
postmortem, annotation, eval-dataset and policy-simulation tools without
executing the agent or calling a model.
"""

from __future__ import annotations

import json
import time
from pathlib import Path
from typing import Any

from . import annotations as _annotations
from . import evals as _evals
from . import postmortem as _postmortem
from .policy import Policy
from .simulate import simulate

__all__ = ["run"]


def run(
    run_id: str,
    *,
    journal: Any = "jackline.db",
    traces: str | Path | None = None,
    annotations_path: str | Path | None = None,
    label: str | None = None,
    note: str = "",
    author: str = "local",
    tags: list[str] | None = None,
    promote: str | Path | None = None,
    policy_path: str | Path | None = None,
    since_ms: int | None = None,
) -> dict[str, Any]:
    """Build the incident review loop for one run.

    Always reads the postmortem; optionally appends an annotation, promotes
    this run's annotations into a versioned eval dataset, and simulates a
    candidate policy over the journal.
    """
    annotations_file = (
        Path(annotations_path)
        if annotations_path
        else _annotations.default_path(journal if isinstance(journal, (str, Path)) else None)
    )
    postmortem = _postmortem.report(
        run_id,
        journal=journal,
        traces=traces,
        annotations=str(annotations_file),
    )
    annotation = None
    if label is not None:
        annotation = _annotations.add(
            annotations_file,
            target="run",
            target_id=run_id,
            label=label,
            note=note,
            author=author,
            run_id=run_id,
            tags=tags,
        )
    dataset = None
    if promote is not None:
        dataset = _evals.cases_from_annotations(
            annotations_file,
            journal=journal,
            run_id=run_id,
            name=Path(promote).stem,
        )
        Path(promote).parent.mkdir(parents=True, exist_ok=True)
        Path(promote).write_text(
            json.dumps(dataset, indent=2, ensure_ascii=False, default=str) + "\n",
            encoding="utf-8",
        )
        dataset["path"] = str(promote)
    policy_simulation = None
    if policy_path is not None:
        policy = Policy.load(policy_path)
        policy_simulation = simulate(policy, journal, since_ms)
    next_steps = [
        f"jackline --journal {journal} show {run_id}",
        f"jackline --journal {journal} annotate {run_id} --label good --note '...'",
    ]
    if dataset is not None:
        next_steps.append(f"jackline --journal {journal} eval {promote} --out report.json")
    if policy_simulation is not None:
        next_steps.append(f"jackline --journal {journal} rollout-gate control.json candidate.json")
    return {
        "type": "jackline-incident-loop/1",
        "version": 1,
        "run_id": run_id,
        "at_ms": int(time.time() * 1000),
        "postmortem": postmortem,
        "annotation": annotation,
        "dataset": dataset,
        "policy_simulation": policy_simulation,
        "next": next_steps,
    }


def render_text(report: dict[str, Any]) -> str:
    pm = report.get("postmortem") or {}
    lines = [
        f"Incident loop for {report.get('run_id')} ({report.get('type')})",
        f"  status: {pm.get('status', '?')} · effects: {(pm.get('counts') or {}).get('effects', 0)} "
        f"· refusals: {(pm.get('counts') or {}).get('refusals', 0)} "
        f"· spend: ${float(pm.get('spent_usd') or 0):.6f}",
    ]
    for finding in pm.get("findings") or []:
        lines.append(f"  finding: {finding}")
    ann = report.get("annotation")
    if ann:
        lines.append(f"  annotation: {ann.get('id')} [{ann.get('label')}] by {ann.get('author')}")
    dataset = report.get("dataset")
    if dataset:
        lines.append(
            f"  dataset: {dataset.get('path')} ({dataset.get('promoted')} promoted, "
            f"{dataset.get('skipped')} skipped, version {dataset.get('version')})"
        )
    sim = report.get("policy_simulation")
    if sim:
        lines.append(
            f"  policy simulation: {sim.get('runs')} runs, {sim.get('calls')} calls, "
            f"{sim.get('runs_blocked')} blocked, {sim.get('runs_need_human')} need human"
        )
    if report.get("next"):
        lines.append("  next:")
        for command in report["next"]:
            lines.append(f"    {command}")
    return "\n".join(lines) + "\n"
