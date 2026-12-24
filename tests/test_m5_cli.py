"""M5: the jackline command line."""

from __future__ import annotations

import json
import shutil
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


async def test_diff_compares_runs_effect_by_effect(tmp_path):
    sys.path.insert(0, str(FIXTURES))
    import cli_agent

    db = tmp_path / "runs.db"
    await jl.start(cli_agent.agent, "1042", run_id="same-a", journal=db)
    await jl.start(cli_agent.agent, "1042", run_id="same-b", journal=db)
    same = cli("--journal", str(db), "--json", "diff", "same-a", "same-b")
    assert same.returncode == 0, same.stdout + same.stderr
    same_json = json.loads(same.stdout)
    assert same_json["identical"] is True
    assert same_json["summary"] == {"only_in_a": 0, "only_in_b": 0, "changed": 0, "unchanged": 1}

    await jl.start(cli_agent.agent, "999", run_id="changed", journal=db)
    changed = cli("--journal", str(db), "--json", "diff", "same-a", "changed")
    assert changed.returncode == 1
    changed_json = json.loads(changed.stdout)
    assert changed_json["identical"] is False
    item = changed_json["calls"]["changed"][0]
    assert item["identity"] == "root#0"
    changed_fields = {c["field"] for c in item["changes"]}
    assert {"args", "outcome"} <= changed_fields
    assert changed_json["calls"]["only_in_a"] == []
    assert changed_json["calls"]["only_in_b"] == []

    text = cli("--journal", str(db), "diff", "same-a", "changed")
    assert text.returncode == 1
    assert "same-a vs changed: different" in text.stdout
    assert "~ root#0" in text.stdout and "args:" in text.stdout

    other = tmp_path / "other.db"
    await jl.start(cli_agent.agent, "1042", run_id="elsewhere", journal=other)
    cross = cli("--journal", str(db), "--json", "diff", "same-a", "elsewhere", "--journal-b", str(other))
    assert cross.returncode == 0, cross.stdout + cross.stderr
    assert json.loads(cross.stdout)["identical"] is True

    await jl.start(cli_agent.agent, "1", run_id="short", journal=db)

    async def extra(run):
        await run.call(cli_agent.lookup, order_id="3")
        await run.call(cli_agent.lookup, order_id="4")

    await jl.start(extra, run_id="two-calls", journal=db)
    nested = cli("--journal", str(db), "--json", "diff", "short", "two-calls")
    assert nested.returncode == 1
    nested_json = json.loads(nested.stdout)
    assert {c["identity"] for c in nested_json["calls"]["only_in_b"]} == {"root#1"}
    assert nested_json["calls"]["changed"][0]["identity"] == "root#0"
    text = cli("--journal", str(db), "diff", "short", "two-calls")
    assert "+ root#1" in text.stdout and "1 only in two-calls" in text.stdout


async def test_diff_reports_refused_and_missing_calls(tmp_path):
    db = tmp_path / "runs.db"
    await _record(db)
    reverse = cli("--journal", str(db), "--json", "diff", "r2", "r1")
    assert reverse.returncode == 1
    reverse_json = json.loads(reverse.stdout)
    assert {c["identity"] for c in reverse_json["calls"]["only_in_a"]} == {"root#1", "root#2"}
    assert reverse_json["calls"]["only_in_a"][1]["kind"] == "refused"

    out = cli("--journal", str(db), "--json", "diff", "r1", "r2")
    assert out.returncode == 1
    parsed = json.loads(out.stdout)
    assert [c["identity"] for c in parsed["calls"]["only_in_b"]] == ["root#1", "root#2"]
    refused = parsed["calls"]["only_in_b"][1]
    assert refused["kind"] == "refused"
    assert refused["refusal"]["code"] == "policy"
    text = cli("--journal", str(db), "diff", "r1", "r2")
    assert "root#2 REFUSED refund" in text.stdout
    assert "only in r2" in text.stdout


async def test_snapshot_cuts_a_run_into_a_portable_fixture_and_resumes(tmp_path):
    @jl.tool(effect="read_only")
    def lookup_num(n: int) -> int:
        return n * 10

    async def two(run: jl.Run):
        first = await run.call(lookup_num, n=1)
        second = await run.call(lookup_num, n=2)
        return [run.reveal(first), run.reveal(second)]

    src = tmp_path / "src.db"
    out = tmp_path / "fixture.journal"
    result = await jl.start(two, run_id="r1", journal=src)
    assert result.status == "completed", result.error

    snap = cli("snapshot", str(src), "r1", "--until", "root#0", "-o", str(out), cwd=tmp_path)
    assert snap.returncode == 0, snap.stdout + snap.stderr
    assert "snapshot r1 ->" in snap.stdout and "through root#0" in snap.stdout
    assert not Path(str(out) + "-wal").exists()
    assert not Path(str(out) + "-shm").exists()

    entries = jl.journal.entries("r1", journal=out)
    assert entries[-1]["kind"] == "result"
    assert not any(e["kind"] == "run_ended" for e in entries)

    copied = tmp_path / "copied.journal"
    shutil.copyfile(out, copied)
    assert jl.journal.entries("r1", journal=copied)[-1]["kind"] == "result"

    resumed = await jl.resume(two, "r1", journal=out)
    assert resumed.status == "completed", resumed.error
    assert resumed.value == [10, 20]
    final = jl.journal.entries("r1", journal=out)
    assert final[-1]["kind"] == "run_ended" and final[-1]["status"] == "completed"

    full = tmp_path / "full.journal"
    whole = cli("--json", "--journal", str(src), "snapshot", "r1", "-o", str(full), cwd=tmp_path)
    assert whole.returncode == 0, whole.stderr
    whole_json = json.loads(whole.stdout)
    assert whole_json["until"] is None and whole_json["entries"] > len(entries)
    assert jl.journal.entries("r1", journal=full)[-1]["kind"] == "run_ended"

    # Close any lingering journalled connection so its WAL checkpoint cannot
    # race with the byte snapshot below.
    import gc

    gc.collect()
    before = out.read_bytes()
    existing = cli("snapshot", str(src), "r1", "--until", "root#0", "-o", str(out), cwd=tmp_path)
    assert existing.returncode == 2
    assert "already exists" in existing.stderr
    gc.collect()
    assert out.read_bytes() == before

    missing_out = tmp_path / "missing.journal"
    missing = cli("snapshot", str(src), "r1", "--until", "root#99", "-o", str(missing_out), cwd=tmp_path)
    assert missing.returncode == 2
    assert "no call `root#99`" in missing.stderr
    assert not missing_out.exists()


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


def test_gateway_journal_entries_render_in_the_cli():
    from jackline.cli import _describe, _summary

    entries = [
        {
            "kind": "run_started",
            "seq": 0,
            "started_at_ms": 1000,
            "input": {"gateway": True, "scope": "platform/org:1", "endpoint": "responses"},
        },
        {
            "kind": "intent",
            "seq": 1,
            "effect_id": 1,
            "effect_kind": "gateway_call",
            "target": "responses:gpt-test",
            "identity": {"task_path": "gateway", "seq": 0},
            "args": {
                "endpoint": "responses",
                "model": "gpt-test",
                "scope": "platform/org:1",
                "verdict": "refused_budget",
                "reserved_micros": 500,
                "input_bound": 10,
                "output_cap": 20,
            },
            "cost_bound": {"usd_micros": 500},
        },
        {
            "kind": "result",
            "seq": 2,
            "effect_id": 1,
            "outcome": {
                "status": "ok",
                "value": {
                    "gateway_call": True,
                    "status": 402,
                    "cost_micros": 0,
                    "note": "refused before reaching the provider",
                },
            },
            "cost": {"usd_micros": 0},
        },
    ]
    summary = _summary("conv-1", entries)
    assert summary["status"] == "gateway"
    assert summary["effects"] == 1
    assert summary["refusals"] == 1
    assert summary["spent_usd_micros"] == 0
    assert "gateway run started" in _describe(entries[0])
    assert "gateway responses gpt-test" in _describe(entries[1])
    assert "refused_budget" in _describe(entries[1])
    assert "gateway call 1" in _describe(entries[2])
    assert "status 402" in _describe(entries[2])


def test_check_flags_more_sdks_os_and_model_sdks_but_not_urllib_parse(tmp_path):
    code = tmp_path / "agent2.py"
    code.write_text(
        "import os, httpx, requests as req\n"
        "from subprocess import run as sh\n"
        "from urllib.parse import urlparse\n"
        "async def agent(run, x):\n"
        "    urlparse(x)\n"
        "    os.system('ls')\n"
        "    sh(['true'])\n"
        "    req.get('https://example.com')\n"
        "    httpx.get('https://example.com')\n"
        "    client.chat.completions.create(model='m')\n"
        "    client.messages.create(model='m')\n"
    )
    out = cli("check", str(code), cwd=tmp_path)
    assert out.returncode == 1, out.stdout
    assert ":5:" not in out.stdout, "urllib.parse is not an unmediated call"
    for line in (6, 7, 8, 9):
        assert f":{line}:" in out.stdout, out.stdout
    assert ":10: client.chat.completions.create" in out.stdout
    assert ":11: client.messages.create" in out.stdout
    assert "calls a model directly" in out.stdout


def test_check_resolves_import_aliases_for_nondeterminism(tmp_path):
    code = tmp_path / "aliases.py"
    code.write_text(
        "import time as t, random as rnd, asyncio as aio\n"
        "from uuid import uuid4 as u4\n"
        "from time import time as now_fn\n"
        "async def agent(run, x):\n"
        "    t.time()\n"
        "    now_fn()\n"
        "    u4()\n"
        "    rnd.random()\n"
        "    aio.gather()\n"
    )
    out = cli("check", str(code), cwd=tmp_path)
    assert out.returncode == 1, out.stdout
    for line in (5, 6, 7, 8, 9):
        assert f":{line}:" in out.stdout, out.stdout
    assert "t.time — use run.now()" in out.stdout
    assert "now_fn — use run.now()" in out.stdout
    assert "u4 — use run.uuid()" in out.stdout
    assert "rnd.random — use run.random()" in out.stdout
    assert "aio.gather — use run.gather()" in out.stdout
