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
