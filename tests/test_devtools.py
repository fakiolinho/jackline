"""Local Jackline devtools server over telemetry traces and journals."""

from __future__ import annotations

import json
import threading
from urllib.request import urlopen

import jackline as jl
from jackline.devtools import create_server


async def test_devtools_serves_traces_journal_and_embed(tmp_path):
    trace_file = tmp_path / "traces.jsonl"
    journal = tmp_path / "runs.db"
    jl.telemetry.configure(trace_file)

    @jl.tool(effect="read_only")
    def lookup(sku: str) -> dict[str, str]:
        return {"sku": sku}

    async def agent(run: jl.Run):
        with jl.telemetry.span("retrieve", kind="RETRIEVER", input={"q": "bed"}) as span:
            span.output = {"docs": 1}
        return run.reveal(await run.call(lookup, sku="AB-1"))

    result = await jl.start(agent, run_id="ui-run", journal=journal)
    assert result.status == "completed", result.error

    server = create_server(journal=journal, traces=trace_file, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        html = urlopen(f"{base}/").read().decode()
        assert "Jackline DevTools" in html and "waterfall" in html
        embed = urlopen(f"{base}/embed.js").read().decode()
        assert "customElements.define" in embed and "jackline-devtools" in embed

        traces = json.loads(urlopen(f"{base}/api/traces").read())
        assert len(traces["traces"]) == 1
        summary = traces["traces"][0]
        assert summary["run_id"] == "ui-run"
        assert summary["span_count"] >= 3
        assert "TOOL" in summary["kinds"] and "RETRIEVER" in summary["kinds"]

        trace_id = summary["trace_id"]
        detail = json.loads(urlopen(f"{base}/api/traces/{trace_id}").read())
        assert {s["kind"] for s in detail["spans"]} >= {"AGENT", "TOOL", "RETRIEVER"}

        runs = json.loads(urlopen(f"{base}/api/journal/runs").read())
        assert any(r["run_id"] == "ui-run" and r["status"] == "completed" for r in runs["runs"])
        entries = json.loads(urlopen(f"{base}/api/journal/runs/ui-run").read())
        assert any(e["kind"] == "intent" for e in entries["entries"])
    finally:
        server.shutdown()
        server.server_close()
        jl.telemetry.reset()


def test_devtools_port_registry_reuses_and_allocates_ports(tmp_path, monkeypatch):
    import socket

    from jackline import devtools

    monkeypatch.setenv("JACKLINE_DEVTOOLS_REGISTRY", str(tmp_path / "devtools.json"))
    journal = tmp_path / "runs.db"
    traces = tmp_path / "traces.jsonl"
    traces.write_text("")

    # Hold a free preferred port so a new project should move to the next free one.
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as probe:
        probe.bind(("127.0.0.1", 0))
        base_port = probe.getsockname()[1]
    monkeypatch.setattr(devtools, "DEFAULT_PORT", base_port)
    blocker = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    blocker.bind(("127.0.0.1", base_port))
    blocker.listen(1)
    try:
        server, entry, reused = devtools.start_devtools_server(
            journal=journal, traces=traces, project="blocked-project"
        )
        assert not reused and server is not None
        assert entry["port"] != base_port
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            # Asking again for the same project reuses the running server.
            again_server, again_entry, again_reused = devtools.start_devtools_server(
                journal=journal, traces=traces, project="blocked-project"
            )
            assert again_reused and again_server is None
            assert again_entry["port"] == entry["port"]
            assert any(s["port"] == entry["port"] for s in devtools.list_devtools_servers())
        finally:
            server.shutdown()
            server.server_close()
            devtools.unregister_devtools_server(entry)
    finally:
        blocker.close()

    # The project remembers its last port and reuses it when free.
    server, entry2, reused2 = devtools.start_devtools_server(journal=journal, traces=traces, project="blocked-project")
    assert not reused2 and server is not None
    assert entry2["port"] == entry["port"]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        # Explicit occupied port is an error instead of silently moving.
        try:
            devtools.start_devtools_server(journal=journal, traces=traces, project="other", port=entry2["port"])
            raise AssertionError("occupied explicit port should fail")
        except OSError:
            pass
        stopped = devtools.stop_devtools_server(project="blocked-project", journal=journal, traces=traces)
        assert [s["port"] for s in stopped] == [entry2["port"]]
    finally:
        server.shutdown()
        server.server_close()
        devtools.unregister_devtools_server(entry2)


def test_devtools_diff_api_and_trace_ui_features(tmp_path):
    import json
    from urllib.request import urlopen

    from jackline.devtools import create_server

    traces = tmp_path / "traces.jsonl"
    now = 1_700_000_000_000
    spans = [
        {
            "trace_id": "t-old",
            "span_id": "s1",
            "parent_span_id": None,
            "name": "run r",
            "kind": "AGENT",
            "start_ms": now,
            "end_ms": now + 20,
            "duration_ms": 20,
            "status": "OK",
            "error": None,
            "run_id": "old",
            "input": [1],
            "output": {"text": "old"},
            "attributes": {"openinference.span.kind": "AGENT", "session.id": "old", "jackline.run_id": "old"},
        },
        {
            "trace_id": "t-old",
            "span_id": "s2",
            "parent_span_id": "s1",
            "name": "llm:mock",
            "kind": "LLM",
            "start_ms": now + 1,
            "end_ms": now + 9,
            "duration_ms": 8,
            "status": "OK",
            "error": None,
            "run_id": "old",
            "input": {"messages": [{"role": "user", "content": "hi"}]},
            "output": {"text": "old"},
            "attributes": {"openinference.span.kind": "LLM", "llm.model_name": "old-model"},
        },
        {
            "trace_id": "t-old",
            "span_id": "s3",
            "parent_span_id": "s1",
            "name": "tool:lookup",
            "kind": "TOOL",
            "start_ms": now + 10,
            "end_ms": now + 15,
            "duration_ms": 5,
            "status": "OK",
            "error": None,
            "run_id": "old",
            "input": {},
            "output": "ok",
            "attributes": {"openinference.span.kind": "TOOL"},
        },
        {
            "trace_id": "t-new",
            "span_id": "n1",
            "parent_span_id": None,
            "name": "run r",
            "kind": "AGENT",
            "start_ms": now + 100,
            "end_ms": now + 125,
            "duration_ms": 25,
            "status": "OK",
            "error": None,
            "run_id": "new",
            "input": [1],
            "output": {"text": "new"},
            "attributes": {"openinference.span.kind": "AGENT", "session.id": "new", "jackline.run_id": "new"},
        },
        {
            "trace_id": "t-new",
            "span_id": "n2",
            "parent_span_id": "n1",
            "name": "llm:mock",
            "kind": "LLM",
            "start_ms": now + 101,
            "end_ms": now + 109,
            "duration_ms": 8,
            "status": "OK",
            "error": None,
            "run_id": "new",
            "input": {"messages": [{"role": "user", "content": "hi"}]},
            "output": {"text": "new"},
            "attributes": {"openinference.span.kind": "LLM", "llm.model_name": "new-model"},
        },
        {
            "trace_id": "t-new",
            "span_id": "n4",
            "parent_span_id": "n1",
            "name": "retriever:docs",
            "kind": "RETRIEVER",
            "start_ms": now + 110,
            "end_ms": now + 115,
            "duration_ms": 5,
            "status": "OK",
            "error": None,
            "run_id": "new",
            "input": {},
            "output": ["doc"],
            "attributes": {"openinference.span.kind": "RETRIEVER"},
        },
    ]
    traces.write_text("\n".join(json.dumps(s) for s in spans) + "\n")
    server = create_server(traces=traces, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        html = urlopen(f"{base}/").read().decode()
        assert "tabCompare" in html and "/api/diff" in html and "renderConversation" in html and 'id="live"' in html
        diff = json.loads(urlopen(f"{base}/api/diff?left=t-old&right=t-new").read())
        assert diff["left_trace_id"] == "t-old" and diff["right_trace_id"] == "t-new"
        assert diff["summary"] == {"added": 1, "removed": 1, "changed": 2, "same": 0}, diff["summary"]
        by_key = {r["key"]: r for r in diff["rows"]}
        assert by_key["AGENT:run r#0"]["status"] == "changed"
        assert "output" in by_key["AGENT:run r#0"]["changes"]
        # run_id/session.id attributes are ignored for semantic comparison.
        assert "attributes" not in by_key["AGENT:run r#0"]["changes"]
        assert by_key["LLM:llm:mock#0"]["status"] == "changed"
        assert "attributes" in by_key["LLM:llm:mock#0"]["changes"]
        assert by_key["TOOL:tool:lookup#0"]["status"] == "removed"
        assert by_key["RETRIEVER:retriever:docs#0"]["status"] == "added"
        assert by_key["TOOL:tool:lookup#0"]["left"]["span_id"] == "s3"
        try:
            urlopen(f"{base}/api/diff?left=t-old&right=missing")
            raise AssertionError("missing trace should 404")
        except Exception as exc:
            assert getattr(exc, "code", None) == 404
    finally:
        server.shutdown()
        server.server_close()
