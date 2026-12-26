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
    assert all("input.value" not in s["attributes"] and "output.value" not in s["attributes"] for s in spans)
    assert all(s["attributes"]["openinference.span.kind"] for s in spans)
    jl.telemetry.reset()


async def test_telemetry_exports_otlp_protobuf_and_rich_attributes(tmp_path):
    import threading
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    from urllib.parse import urlparse

    received: list[tuple[str, dict[str, str], bytes]] = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format, *args):
            return

        def do_POST(self):
            length = int(self.headers.get("content-length") or 0)
            body = self.rfile.read(length)
            received.append((urlparse(self.path).path, {k.lower(): v for k, v in self.headers.items()}, body))
            self.send_response(200)
            self.end_headers()

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    port = server.server_address[1]
    try:
        jl.telemetry.configure(otlp_endpoint=f"http://127.0.0.1:{port}", otlp_headers={"x-project-name": "proj"})

        @jl.tool(effect="read_only")
        def lookup(sku: str) -> dict:
            return {"sku": sku, "name": "bed"}

        async def agent(run):
            return run.reveal(await run.call(lookup, sku="AB-1"))

        result = await jl.start(agent, run_id="otlp-run", journal=jl.journal.memory())
        assert result.status == "completed", result.error
        jl.telemetry.flush()
        assert received, "expected an OTLP export"
        path, headers, body = received[0]
        assert path == "/v1/traces"
        assert headers.get("content-type", "").startswith("application/x-protobuf")
        assert headers.get("x-project-name") == "proj"
        assert b"openinference.span.kind" in body
        assert b"TOOL" in body
        assert b"lookup" in body
        # Rich OpenInference payload attributes are present on recorded spans.
        tool = next(s for s in jl.telemetry.recent() if s["kind"] == "TOOL")
        assert "input.value" in tool["attributes"] and "output.value" in tool["attributes"]
        # LLM enrichment helper adds token-count/provider fields.
        span = jl.telemetry.Span("llm:test", "LLM")
        jl.telemetry.enrich_llm(
            span,
            {"model": "gpt-test", "usage": {"input_tokens": 100, "cached_tokens": 40, "output_tokens": 20}},
            "openai:gpt-test",
        )
        assert span.attributes["llm.system"] == "openai"
        assert span.attributes["llm.model_name"] == "gpt-test"
        assert span.attributes["llm.token_count.prompt"] == 100
        assert span.attributes["llm.token_count.completion"] == 20
        assert span.attributes["llm.token_count.total"] == 120
        assert span.attributes["llm.token_count.prompt_details.cache_read"] == 40
    finally:
        server.shutdown()
        server.server_close()
        jl.telemetry.reset()


async def test_env_triggered_tracing_omits_payloads_and_writes_owner_only_files(tmp_path, monkeypatch):
    import os
    import stat

    trace_file = tmp_path / "env-traces.jsonl"
    monkeypatch.setenv("JACKLINE_TRACE_FILE", str(trace_file))
    monkeypatch.delenv("JACKLINE_TRACE_PAYLOADS", raising=False)
    jl.telemetry.reset()
    try:

        @jl.tool(effect="read_only")
        def lookup(sku: str) -> dict[str, str]:
            return {"sku": sku, "secret": "not recorded"}

        async def agent(run: jl.Run):
            return run.reveal(await run.call(lookup, sku="AB-1"))

        result = await jl.start(agent, run_id="env-trace", journal=jl.journal.memory())
        assert result.status == "completed", result.error
        spans = [json.loads(line) for line in trace_file.read_text().splitlines()]
        assert spans and all(s["input"] is None and s["output"] is None for s in spans)
        if os.name != "nt":
            assert stat.S_IMODE(os.stat(trace_file).st_mode) == 0o600
    finally:
        jl.telemetry.reset()
