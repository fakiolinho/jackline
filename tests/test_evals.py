"""Eval/dataset/experiment layer over recorded runs."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

import jackline as jl


def _cli(*args: str, cwd: Path) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, "-m", "jackline.cli", *args], capture_output=True, text=True, cwd=cwd)


async def _record(db: Path) -> None:
    @jl.tool(effect="read_only")
    def lookup(order_id: str) -> dict:
        return {"id": order_id, "total": 42.5}

    @jl.tool(effect="irreversible")
    def refund(order_id: str, amount: float) -> str:
        return "refunded"

    async def good(run: jl.Run):
        return run.reveal(await run.call(lookup, order_id="1042"))

    await jl.start(good, run_id="good-run", journal=db)

    async def tainted(run: jl.Run):
        run.reveal(await run.call(lookup, order_id="1"))
        await run.call(refund, order_id="1", amount=1.0)

    await jl.start(tainted, run_id="blocked-run", journal=db, policy=jl.Policy([jl.requires_trusted("refund")]))


async def test_eval_cases_checks_judge_and_cli_report(tmp_path):
    db = tmp_path / "runs.db"
    await _record(db)
    cases = [
        {
            "id": "good",
            "run_id": "good-run",
            "expect": {
                "status": "completed",
                "refused": False,
                "tools_include": ["lookup"],
                "result_contains": "42.5",
                "max_effects": 2,
            },
        },
        {
            "id": "blocked",
            "run_id": "blocked-run",
            "expect": {"status": "failed", "refused": True, "tools_include": ["lookup"], "tools_exclude": ["refund"]},
        },
    ]
    report = jl.evals.run_eval(cases, journal=db, name="smoke")
    assert report["total"] == 2 and report["passed"] == 2 and report["failed"] == 0
    assert all(c["passed"] for c in report["cases"])

    seen = []

    def judge(ctx):
        seen.append(ctx["case"]["id"])
        return (ctx["status"] == "completed", "status check")

    judged = jl.evals.run_eval(cases[:1], journal=db, judge=judge)
    assert judged["cases"][0]["passed"] and seen == ["good"]
    failed = jl.evals.run_eval([{"id": "fail", "run_id": "good-run", "expect": {"status": "failed"}}], journal=db)
    assert failed["failed"] == 1 and not failed["cases"][0]["checks"][0]["passed"]

    cases_path = tmp_path / "cases.json"
    cases_path.write_text(json.dumps({"name": "smoke", "cases": cases}))
    out = tmp_path / "report.json"
    res = _cli("--journal", str(db), "--json", "eval", str(cases_path), "--out", str(out), cwd=tmp_path)
    assert res.returncode == 0, res.stdout + res.stderr
    saved = json.loads(out.read_text())
    assert saved["passed"] == 2 and saved["name"] == "smoke"
    assert json.loads(res.stdout)["passed"] == 2

    # A previously passing case now failing is reported as a regression.
    baseline = json.loads(json.dumps(saved))
    baseline["cases"][0]["passed"] = True
    baseline_path = tmp_path / "baseline.json"
    baseline_path.write_text(json.dumps(baseline))
    failing_cases = tmp_path / "failing.json"
    failing_cases.write_text(json.dumps([{"id": "good", "run_id": "good-run", "expect": {"status": "failed"}}]))
    reg = _cli(
        "--journal",
        str(db),
        "--json",
        "eval",
        str(failing_cases),
        "--baseline",
        str(baseline_path),
        cwd=tmp_path,
    )
    assert reg.returncode == 1
    assert json.loads(reg.stdout)["comparison"]["regressions"][0]["id"] == "good"


async def test_eval_can_replay_with_an_agent_and_reads_jsonl(tmp_path):
    db = tmp_path / "runs.db"
    await _record(db)
    cases = tmp_path / "cases.jsonl"
    cases.write_text(
        json.dumps({"id": "replayed", "run_id": "good-run", "expect": {"status": "completed", "refused": False}}) + "\n"
    )
    # The agent lives in this test module; run with PYTHONPATH so module import works.
    import os

    res = subprocess.run(
        [
            sys.executable,
            "-m",
            "jackline.cli",
            "--journal",
            str(db),
            "--json",
            "eval",
            str(cases),
            "--agent",
            "test_evals:_good_agent",
        ],
        capture_output=True,
        text=True,
        cwd=Path(__file__).parent,
        env={**os.environ, "PYTHONPATH": str(Path(__file__).parent)},
    )
    assert res.returncode == 0, res.stdout + res.stderr
    assert json.loads(res.stdout)["passed"] == 1


async def _good_agent(run: jl.Run):
    @jl.tool(effect="read_only")
    def lookup(order_id: str) -> dict:
        return {"id": order_id, "total": 42.5}

    return run.reveal(await run.call(lookup, order_id="1042"))
