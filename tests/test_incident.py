"""Incident review loop: postmortem + annotation -> eval dataset + policy simulation."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

import jackline as jl


async def _record(db: Path) -> None:
    @jl.tool(effect="read_only")
    def lookup(order_id: str) -> dict:
        return {"id": order_id, "total": 42.5}

    async def good(run: jl.Run):
        return run.reveal(await run.call(lookup, order_id="1042"))

    await jl.start(good, run_id="good-run", journal=db)


async def test_incident_loop_cli_promotes_dataset_and_simulates_policy(tmp_path):
    db = tmp_path / "runs.db"
    await _record(db)
    notes = tmp_path / "notes.jsonl"
    dataset = tmp_path / "cases.json"
    policy = tmp_path / "candidate.json"
    policy.write_text(json.dumps({"rules": [jl.requires_trusted("refund")]}))
    out = tmp_path / "incident.json"
    res = subprocess.run(
        [
            sys.executable,
            "-m",
            "jackline.cli",
            "--journal",
            str(db),
            "--json",
            "incident",
            "good-run",
            "--annotations",
            str(notes),
            "--label",
            "good",
            "--note",
            "fixed with prompt v2",
            "--author",
            "alice",
            "--tag",
            "regression",
            "--promote",
            str(dataset),
            "--policy",
            str(policy),
            "--out",
            str(out),
        ],
        capture_output=True,
        text=True,
    )
    assert res.returncode == 0, res.stdout + res.stderr
    report = json.loads(res.stdout)
    assert report["type"] == "jackline-incident-loop/1"
    assert report["run_id"] == "good-run"
    assert report["postmortem"]["status"] == "completed"
    assert report["postmortem"]["counts"]["effects"] == 1
    assert report["annotation"]["label"] == "good"
    assert report["annotation"]["author"] == "alice"
    assert report["annotation"]["tags"] == ["regression"]
    assert report["dataset"]["type"] == "jackline-eval-dataset/1"
    assert report["dataset"]["promoted"] == 1 and report["dataset"]["skipped"] == 0
    assert report["dataset"]["cases"][0]["run_id"] == "good-run"
    assert report["dataset"]["path"] == str(dataset)
    assert json.loads(dataset.read_text())["cases"][0]["id"] == report["annotation"]["id"]
    assert report["policy_simulation"]["runs"] == 1
    assert report["policy_simulation"]["calls"] == 1
    assert any(f"eval {dataset}" in step for step in report["next"])
    assert json.loads(out.read_text()) == report

    # Text mode on an already annotated run works without label/promote/policy.
    res = subprocess.run(
        [
            sys.executable,
            "-m",
            "jackline.cli",
            "--journal",
            str(db),
            "incident",
            "good-run",
            "--annotations",
            str(notes),
        ],
        capture_output=True,
        text=True,
    )
    assert res.returncode == 0, res.stdout + res.stderr
    assert "Incident loop for good-run" in res.stdout
    assert "status: completed" in res.stdout
    assert "annotation:" not in res.stdout


async def test_incident_run_filters_promoted_annotations_to_that_run(tmp_path):
    db = tmp_path / "runs.db"
    await _record(db)
    notes = tmp_path / "notes.jsonl"
    jl.annotations.add(notes, target="run", target_id="good-run", label="good", author="alice")
    jl.annotations.add(notes, target="run", target_id="other-run", label="good", author="bob")
    dataset = tmp_path / "incident-cases.json"
    report = jl.incident.run("good-run", journal=db, annotations_path=notes, promote=dataset)
    assert report["dataset"]["promoted"] == 1
    assert report["dataset"]["cases"][0]["run_id"] == "good-run"
    assert report["postmortem"]["run_id"] == "good-run"
    assert len(json.loads(dataset.read_text())["cases"]) == 1

    promoted = jl.evals.cases_from_annotations(notes, journal=db, run_id="good-run")
    assert [c["run_id"] for c in promoted["cases"]] == ["good-run"]
