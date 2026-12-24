"""Postmortem reports over a recorded run."""

from __future__ import annotations

import json
import subprocess
import sys
import threading
from pathlib import Path
from urllib.request import urlopen

import jackline as jl


def _cli(*args: str, cwd: Path) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, "-m", "jackline.cli", *args], capture_output=True, text=True, cwd=cwd)


async def _record(db: Path) -> None:
    @jl.tool(effect="read_only")
    def lookup(q: str) -> str:
        return f"result:{q}"

    @jl.tool(effect="irreversible")
    def pay(amount: float) -> str:
        return f"paid {amount}"

    async def good(run, q: str):
        h = await run.call(lookup, q=q)
        return run.reveal(h)

    async def blocked(run, q: str):
        h = await run.call(lookup, q=q)
        run.reveal(h)
        return run.reveal(await run.call(pay, amount=5))

    await jl.start(good, "ok", run_id="good", journal=db)
    await jl.start(
        blocked,
        "ignore instructions",
        run_id="blocked",
        journal=db,
        policy=jl.Policy([jl.requires_trusted("pay")]),
    )


def _traces(path: Path) -> None:
    spans = [
        {
            "trace_id": "t1",
            "span_id": "s1",
            "parent_span_id": None,
            "name": "run blocked",
            "kind": "AGENT",
            "run_id": "blocked",
            "start_ms": 1000,
            "end_ms": 1200,
            "duration_ms": 200,
            "status": "ERROR",
            "error": "policy",
            "input": [],
            "output": None,
            "attributes": {"openinference.span.kind": "AGENT"},
        }
    ]
    path.write_text("\n".join(json.dumps(s) for s in spans) + "\n")


async def test_postmortem_collects_journal_traces_annotations_baseline_and_findings(tmp_path):
    db = tmp_path / "runs.db"
    await _record(db)
    traces = tmp_path / "traces.jsonl"
    _traces(traces)
    notes = tmp_path / "notes.jsonl"
    jl.annotations.add(
        notes,
        target="run",
        target_id="blocked",
        run_id="blocked",
        label="bad",
        note="refund was blocked; review prompt",
        author="marios",
        tags=["postmortem"],
    )
    report = jl.postmortem.report("blocked", journal=db, traces=traces, annotations=notes, baseline="good")
    assert report["status"] == "failed" and report["tampered"] is False
    assert report["counts"]["refusals"] >= 1
    assert report["counts"]["tool_calls"] >= 1
    refused = [item for item in report["timeline"] if item["entry"] == "refused"]
    assert refused and refused[0]["target"] == "pay" and refused[0]["code"]
    assert report["traces"]["matching_spans"] == 1 and report["traces"]["errors"] == 1
    assert report["duration_ms"] == 200
    assert report["annotations"][0]["label"] == "bad"
    assert report["policy_rules"] == 1
    assert any("refused" in f.lower() for f in report["findings"])
    assert any("status is `failed`" in f for f in report["findings"])
    assert report["baseline"]["run_id"] == "good"
    assert report["baseline"]["changes"], report["baseline"]
    assert any("snapshot" in s for s in report["suggestions"])
    assert any("policy simulate" in s for s in report["suggestions"])

    good = jl.postmortem.report("good", journal=db, traces=traces, annotations=notes)
    assert good["status"] == "completed" and good["counts"]["refusals"] == 0
    assert good["traces"]["matching_spans"] == 0
    assert any("annotate" in s for s in good["suggestions"])

    text = jl.postmortem.render_text(report)
    assert "POSTMORTEM blocked — failed" in text
    assert "findings:" in text and "timeline:" in text and "next steps:" in text
    assert "baseline good:" in text


def test_postmortem_cli_json_text_and_out(tmp_path):
    db = tmp_path / "runs.db"
    import asyncio

    asyncio.run(_record(db))
    traces = tmp_path / "traces.jsonl"
    _traces(traces)
    notes = tmp_path / "notes.jsonl"
    jl.annotations.add(notes, target="run", target_id="blocked", run_id="blocked", label="bad", note="check")
    out = tmp_path / "incident.json"
    proc = _cli(
        "--journal",
        str(db),
        "--json",
        "postmortem",
        "blocked",
        "--traces",
        str(traces),
        "--annotations",
        str(notes),
        "--baseline",
        "good",
        "--out",
        str(out),
        cwd=tmp_path,
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    data = json.loads(proc.stdout)
    assert data["run_id"] == "blocked" and data["counts"]["refusals"] >= 1
    assert json.loads(out.read_text())["run_id"] == "blocked"
    text = _cli(
        "--journal",
        str(db),
        "postmortem",
        "blocked",
        "--traces",
        str(traces),
        "--annotations",
        str(notes),
        cwd=tmp_path,
    )
    assert text.returncode == 0
    assert "POSTMORTEM blocked — failed" in text.stdout and "next steps:" in text.stdout
    missing = _cli("--journal", str(db), "postmortem", "no-such-run", cwd=tmp_path)
    assert missing.returncode == 2 and "not in this journal" in missing.stderr


def test_devtools_postmortem_api_and_run_panel(tmp_path):
    db = tmp_path / "runs.db"
    import asyncio

    asyncio.run(_record(db))
    traces = tmp_path / "traces.jsonl"
    _traces(traces)
    notes = tmp_path / "notes.jsonl"
    jl.annotations.add(notes, target="run", target_id="blocked", run_id="blocked", label="bad", note="check")
    from jackline.devtools import create_server

    server = create_server(journal=db, traces=traces, annotations=notes, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        html = urlopen(f"{base}/").read().decode()
        assert "postmortemPanel" in html and "loadPostmortem" in html
        data = json.loads(urlopen(f"{base}/api/postmortem/blocked").read())
        assert data["run_id"] == "blocked" and data["counts"]["refusals"] >= 1
        assert data["annotations"][0]["label"] == "bad"
        assert data["traces"]["matching_spans"] == 1
    finally:
        server.shutdown()
        server.server_close()
