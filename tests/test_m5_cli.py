"""M5: the jackline command line."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

import jackline as jl

FIXTURES = Path(__file__).parent / "fixtures"


def cli(*args: str, cwd: Path = FIXTURES) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, "-m", "jackline.cli", *args], capture_output=True, text=True, cwd=cwd)


async def _record(db: Path) -> None:
    sys.path.insert(0, str(FIXTURES))
    import cli_agent

    await jl.start(cli_agent.agent, "1042", run_id="r1", journal=db, budget=jl.Budget(usd=1.0))
    policy = jl.Policy([jl.requires_trusted("refund")])

    async def tainted(run):
        await run.call(cli_agent.lookup, order_id="1")
        run.reveal(await run.call(cli_agent.lookup, order_id="2"))
        await run.call(cli_agent.refund, order_id="1", amount=1.0)

    await jl.start(tainted, run_id="r2", journal=db, policy=policy)


async def test_runs_show_and_explain(tmp_path):
    db = tmp_path / "runs.db"
    await _record(db)

    runs = json.loads(cli("--journal", str(db), "--json", "runs").stdout)
    assert {r["run_id"]: r["status"] for r in runs} == {"r1": "completed", "r2": "failed"}
    assert next(r for r in runs if r["run_id"] == "r2")["refusals"] == 1

    show = cli("--journal", str(db), "show", "r2")
    assert show.returncode == 0 and "REFUSED refund [policy]" in show.stdout

    explain = cli("--journal", str(db), "explain", "r2", "root#2")
    assert explain.returncode == 0
    assert "untrusted context" in explain.stdout and "lookup@root#1" in explain.stdout


async def test_replay_and_verify_exit_codes(tmp_path):
    db = tmp_path / "runs.db"
    await _record(db)
    assert cli("--journal", str(db), "replay", "cli_agent:agent", "r1").returncode == 0
    bad = cli("--journal", str(db), "replay", "cli_agent:changed_agent", "r1")
    assert bad.returncode == 1 and "different" in bad.stdout


def test_check_flags_non_determinism_and_unmediated_calls(tmp_path):
    code = tmp_path / "agent.py"
    code.write_text(
        "import time, requests, random\n"
        "async def agent(run, x):\n"
        "    t = time.time()\n"
        "    r = requests.get('https://example.com')\n"
        "    return random.random()\n"
        "def helper(y):\n"
        "    return time.time()  # not an agent function: ignored\n"
    )
    out = cli("check", str(code), cwd=tmp_path)
    assert out.returncode == 1
    assert ":3: time.time" in out.stdout and ":4: requests.get" in out.stdout and ":5: random.random" in out.stdout
    assert ":7:" not in out.stdout


def test_version_prints_the_installed_version():
    out = cli("--version")
    assert out.returncode == 0
    assert out.stdout.strip() == f"jackline {jl.__version__}"
