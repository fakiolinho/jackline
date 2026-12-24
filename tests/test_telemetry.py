"""OpenInference-shaped local telemetry for runs and custom steps."""

from __future__ import annotations

import json

import jackline as jl


async def test_trace_records_run_tool_and_custom_span_tree(tmp_path):
    trace_file = tmp_path / "traces.jsonl"
    jl.telemetry.configure(trace_file)

    @jl.tool(effect="read_only")
    def lookup_sku(sku: str) -> dict[str, str]:
        return {"sku": sku, "name": "bed"}

    async def agent(run: jl.Run):
        with jl.telemetry.span("retrieve", kind="RETRIEVER", input={"q": "bed 150x200"}) as span:
            span.output = {"documents": [{"id": "doc-1"}]}
        handle = await run.call(lookup_sku, sku="AB-1")
        return run.reveal(handle)

    result = await jl.start(agent, run_id="trace-run", journal=jl.journal.memory())
    assert result.status == "completed", result.error

    spans = [json.loads(line) for line in trace_file.read_text().splitlines()]
    assert len(spans) >= 3
    root = next(s for s in spans if s["kind"] == "AGENT")
    tool = next(s for s in spans if s["kind"] == "TOOL")
    retrieve = next(s for s in spans if s["kind"] == "RETRIEVER")
    assert root["trace_id"] == tool["trace_id"] == retrieve["trace_id"]
    assert root["run_id"] == "trace-run"
    assert root["parent_span_id"] is None
    assert tool["parent_span_id"] == root["span_id"]
    assert retrieve["parent_span_id"] == root["span_id"]
    assert tool["attributes"]["openinference.span.kind"] == "TOOL"
    assert tool["attributes"]["tool.name"] == "lookup_sku"
    assert tool["input"] == {"sku": "AB-1"}
    assert tool["output"] == {"sku": "AB-1", "name": "bed"}
    assert retrieve["input"] == {"q": "bed 150x200"}
    assert retrieve["output"] == {"documents": [{"id": "doc-1"}]}
    assert tool["status"] == "OK"
    assert jl.telemetry.recent()[-1]["trace_id"] == root["trace_id"]
    jl.telemetry.reset()


async def test_trace_can_omit_payloads(tmp_path):
    trace_file = tmp_path / "traces.jsonl"
    jl.telemetry.configure(trace_file, capture_payloads=False)

    @jl.tool(effect="read_only")
    def lookup_sku(sku: str) -> dict[str, str]:
        return {"sku": sku, "secret": "not recorded"}

    async def agent(run: jl.Run):
        return run.reveal(await run.call(lookup_sku, sku="AB-1"))

    result = await jl.start(agent, run_id="trace-private", journal=jl.journal.memory())
    assert result.status == "completed", result.error
    spans = [json.loads(line) for line in trace_file.read_text().splitlines()]
    assert all(s["input"] is None and s["output"] is None for s in spans)
    assert all(s["attributes"]["openinference.span.kind"] for s in spans)
    jl.telemetry.reset()
