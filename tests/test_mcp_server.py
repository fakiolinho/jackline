"""Read-only Jackline MCP server: stdio JSON-RPC and tool calls."""

from __future__ import annotations

import json
import subprocess
import sys

import jackline as jl
from jackline import mcp_server


async def _record(db, dataset) -> None:
    @jl.tool(effect="read_only")
    def lookup(q: str) -> str:
        return f"result:{q}"

    async def agent(run: jl.Run):
        return run.reveal(await run.call(lookup, q="hello"))

    await jl.start(agent, run_id="mcp-run", journal=db)
    jl.evals.save_dataset(
        dataset,
        [{"id": "case-1", "run_id": "mcp-run", "expect": {"status": "completed", "result_contains": "result:hello"}}],
        name="mcp-dataset",
    )
    jl.annotations.add(
        str(db) + ".annotations.jsonl",
        target="run",
        target_id="mcp-run",
        label="good",
        run_id="mcp-run",
    )


def test_mcp_server_handles_tools_and_errors_without_mutating(tmp_path):
    import asyncio

    db = tmp_path / "runs.db"
    dataset = tmp_path / "cases.json"
    report = tmp_path / "eval.json"
    asyncio.run(_record(db, dataset))
    report.write_text(json.dumps({"type": "jackline-eval-report/1", "cases": [], "passed": 0, "failed": 0}))
    server = mcp_server.JacklineMcp(
        journal=db,
        datasets=[dataset],
        annotations=str(db) + ".annotations.jsonl",
        eval_reports=[report],
    )
    init = mcp_server.handle(
        server,
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
    )
    assert init["result"]["protocolVersion"] == "2025-06-18"
    assert init["result"]["capabilities"]["tools"]["listChanged"] is False
    assert mcp_server.handle(server, {"jsonrpc": "2.0", "method": "notifications/initialized"}) is None
    tools = mcp_server.handle(server, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"})["result"]["tools"]
    names = {t["name"] for t in tools}
    assert {
        "list_runs",
        "show_run",
        "list_datasets",
        "show_dataset",
        "run_eval",
        "list_annotations",
        "list_eval_reports",
        "show_eval_report",
    } <= names
    assert all(isinstance(t["inputSchema"], dict) for t in tools)

    def call(name, args=None):
        return mcp_server.handle(
            server,
            {"jsonrpc": "2.0", "id": 10, "method": "tools/call", "params": {"name": name, "arguments": args or {}}},
        )

    runs = call("list_runs")["result"]["structuredContent"]["runs"]
    assert runs[0]["run_id"] == "mcp-run" and runs[0]["status"] == "completed" and "lookup" in runs[0]["tools"]
    shown = call("show_run", {"run_id": "mcp-run"})["result"]["structuredContent"]
    assert shown["entries"] and shown["status"] == "completed"
    datasets = call("list_datasets")["result"]["structuredContent"]["datasets"]
    assert datasets[0]["name"] == "mcp-dataset" and datasets[0]["total"] == 1
    dataset_view = call("show_dataset", {"dataset": "mcp-dataset"})["result"]["structuredContent"]
    assert dataset_view["cases"][0]["id"] == "case-1"
    result = call("run_eval", {"dataset": "mcp-dataset"})["result"]["structuredContent"]
    assert result["passed"] == 1 and result["failed"] == 0
    annotations = call("list_annotations", {"run_id": "mcp-run"})["result"]["structuredContent"]["annotations"]
    assert annotations and annotations[0]["label"] == "good"
    reports = call("list_eval_reports")["result"]["structuredContent"]["reports"]
    assert reports and reports[0]["name"] == "eval.json"
    report_view = call("show_eval_report", {"report": "eval.json"})["result"]["structuredContent"]
    assert report_view["type"] == "jackline-eval-report/1"

    # Unknown tools are JSON-RPC errors; bad/forbidden arguments are tool errors.
    assert call("make_coffee")["error"]["code"] == -32602
    bad = call("show_run", {})["result"]
    assert bad["isError"] is True and "run_id" in bad["content"][0]["text"]
    forbidden = call("show_dataset", {"dataset": "/etc/passwd"})["result"]
    assert forbidden["isError"] is True and "not configured" in forbidden["content"][0]["text"]
    assert mcp_server.handle(server, {"jsonrpc": "2.0", "id": 3, "method": "bogus"})["error"]["code"] == -32601


def test_mcp_cli_serves_newline_delimited_jsonrpc(tmp_path):
    import asyncio

    db = tmp_path / "runs.db"
    dataset = tmp_path / "cases.json"
    asyncio.run(_record(db, dataset))
    messages = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18"}},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}},
        {
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {"name": "run_eval", "arguments": {"dataset": "mcp-dataset"}},
        },
        {"jsonrpc": "2.0", "id": 4, "method": "ping"},
    ]
    proc = subprocess.run(
        [sys.executable, "-m", "jackline.cli", "--journal", str(db), "mcp", "--dataset", str(dataset)],
        input="\n".join(json.dumps(m) for m in messages) + "\n",
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert proc.returncode == 0, proc.stderr
    responses = [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]
    assert [r["id"] for r in responses] == [1, 2, 3, 4]
    assert responses[0]["result"]["serverInfo"]["name"] == "jackline"
    assert responses[3]["result"] == {}
    evaluated = responses[2]["result"]["structuredContent"]
    assert evaluated["passed"] == 1 and evaluated["failed"] == 0
