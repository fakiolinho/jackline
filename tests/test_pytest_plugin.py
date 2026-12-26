"""Pytest plugin: jackline_gate fixture runs eval/regression gates."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

import jackline as jl


async def _record(db: Path) -> None:
    @jl.tool(effect="read_only")
    def lookup(q: str) -> str:
        return f"result:{q}"

    async def agent(run: jl.Run):
        return run.reveal(await run.call(lookup, q="ok"))

    await jl.start(agent, run_id="plugin-run", journal=db)


def test_jackline_gate_fixture_passes_and_fails_as_a_pytest_test(tmp_path):
    import asyncio

    db = tmp_path / "runs.db"
    asyncio.run(_record(db))
    good = tmp_path / "good.json"
    good.write_text(json.dumps([{"id": "g", "run_id": "plugin-run", "expect": {"status": "completed"}}]))
    bad = tmp_path / "bad.json"
    bad.write_text(json.dumps([{"id": "b", "run_id": "plugin-run", "expect": {"status": "failed"}}]))
    test_file = tmp_path / "test_evals_plugin.py"
    test_file.write_text(
        f"""
import json
from pathlib import Path

def test_passes(jackline_gate, tmp_path):
    report = jackline_gate({str(good)!r}, journal={str(db)!r}, min_pass_rate=1.0, out=tmp_path / "out.json")
    assert report["gate"]["ok"] is True
    assert report["passed"] == 1
    saved = json.loads((tmp_path / "out.json").read_text())
    assert saved["gate"]["type"] == "jackline-eval-gate/1"

def test_fails(jackline_gate):
    jackline_gate({str(bad)!r}, journal={str(db)!r})
"""
    )
    result = subprocess.run(
        [sys.executable, "-m", "pytest", "-q", str(test_file)],
        capture_output=True,
        text=True,
        cwd=tmp_path,
        env={"PYTHONPATH": str(Path(__file__).resolve().parent.parent / "python"), **__import__("os").environ},
    )
    assert result.returncode == 1, result.stdout + result.stderr
    assert "1 passed" in result.stdout and "1 failed" in result.stdout, result.stdout
    assert "Jackline eval gate failed" in result.stdout
