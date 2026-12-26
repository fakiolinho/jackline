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


def test_devtools_ingests_otlp_json_gateway_spans(tmp_path):
    import json
    from urllib.error import HTTPError
    from urllib.request import Request, urlopen

    from jackline.devtools import create_server

    traces = tmp_path / "traces.jsonl"
    traces.write_text("")
    server = create_server(traces=traces, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"

    def post(path, body, headers=None):
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        req = Request(
            f"{base}{path}",
            data=data,
            headers={"content-type": "application/json", **(headers or {})},
            method="POST",
        )
        try:
            with urlopen(req) as resp:
                return resp.status, json.loads(resp.read())
        except HTTPError as exc:
            return exc.code, json.loads(exc.read())

    payload = {
        "resourceSpans": [
            {
                "resource": {"attributes": [{"key": "service.name", "value": {"stringValue": "jackline-gateway"}}]},
                "scopeSpans": [
                    {
                        "scope": {"name": "jackline-gateway"},
                        "spans": [
                            {
                                "traceId": "a" * 32,
                                "spanId": "b" * 16,
                                "parentSpanId": "",
                                "name": "gateway call",
                                "kind": 3,
                                "startTimeUnixNano": "1700000000000000000",
                                "endTimeUnixNano": "1700000001500000000",
                                "attributes": [
                                    {"key": "openinference.span.kind", "value": {"stringValue": "LLM"}},
                                    {"key": "jackline.run_id", "value": {"stringValue": "gw-run"}},
                                    {"key": "llm.system", "value": {"stringValue": "openai"}},
                                    {"key": "llm.token_count.prompt", "value": {"intValue": "120"}},
                                    {"key": "jackline.cache_hit", "value": {"boolValue": True}},
                                    {"key": "input.value", "value": {"stringValue": '{"q":"hi"}'}},
                                ],
                                "status": {"code": 1},
                            },
                            {
                                "traceId": "a" * 32,
                                "spanId": "c" * 16,
                                "parentSpanId": "b" * 16,
                                "name": "tool refund",
                                "startTimeUnixNano": "1700000000020000000",
                                "endTimeUnixNano": "1700000000080000000",
                                "attributes": [
                                    {"key": "openinference.span.kind", "value": {"stringValue": "TOOL"}},
                                    {"key": "tool.name", "value": {"stringValue": "refund"}},
                                    {"key": "output.value", "value": {"stringValue": "[]"}},
                                ],
                                "status": {"code": 2, "message": "blocked by policy"},
                            },
                        ],
                    }
                ],
            }
        ]
    }
    try:
        status, accepted = post("/v1/traces", payload)
        assert status == 200 and accepted == {"accepted": 2}
        data = json.loads(urlopen(f"{base}/api/traces").read())
        assert len(data["traces"]) == 1
        summary = data["traces"][0]
        assert summary["trace_id"] == "a" * 32 and summary["span_count"] == 2
        assert summary["run_id"] == "gw-run" and summary["has_error"] is True
        assert summary["kinds"] == ["LLM", "TOOL"]
        spans = {s["span_id"]: s for s in data["spans"]}
        parent = spans["b" * 16]
        assert parent["parent_span_id"] is None and parent["kind"] == "LLM"
        assert parent["duration_ms"] == 1500 and parent["output"] is None
        assert parent["input"] == {"q": "hi"}
        assert parent["attributes"]["llm.token_count.prompt"] == 120
        assert parent["attributes"]["jackline.cache_hit"] is True
        assert parent["attributes"]["service.name"] == "jackline-gateway"
        child = spans["c" * 16]
        assert child["parent_span_id"] == "b" * 16 and child["kind"] == "TOOL"
        assert child["status"] == "ERROR" and child["error"] == "blocked by policy"
        assert child["output"] == []

        # Logs are accepted and ignored; invalid/auth cases fail closed.
        status, _ = post("/v1/logs", {"resourceLogs": []})
        assert status == 200
        status, err = post("/v1/traces", b"{not json}")
        assert status == 400 and "invalid OTLP JSON" in err["error"]
        status, err = post("/v1/traces", b"\x0a\x00", headers={"content-type": "application/x-protobuf"})
        assert status == 415 and "OTLP JSON only" in err["error"]
        status, err = post("/v1/traces", payload, headers={"origin": "http://evil.example"})
        assert status == 403 and "cross-origin" in err["error"]
    finally:
        server.shutdown()
        server.server_close()


def test_devtools_dialogue_tab_and_embed_drawer(tmp_path):
    from urllib.request import urlopen

    from jackline.devtools import create_server

    traces = tmp_path / "traces.jsonl"
    traces.write_text("")
    server = create_server(traces=traces, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        html = urlopen(f"{base}/").read().decode()
        assert "tabDialogue" in html and "loadDialogue" in html and "renderBubble" in html
        assert "Reconstructed from recorded LLM messages" in html
        embed = urlopen(f"{base}/embed.js").read().decode()
        assert "jackline-devtools-drawer" in embed and "jackline-devtools" in embed
        assert "JacklineDevtoolsDrawer" in embed and "api.mount" in embed and "api.open" in embed
        assert 'role", "dialog"' in embed and "jackline-open" in embed and "jackline-close" in embed
        assert "Escape" in embed and "attachShadow" in embed
    finally:
        server.shutdown()
        server.server_close()


async def test_devtools_playground_runs_budgeted_agent_and_guards(tmp_path):
    from urllib.error import HTTPError
    from urllib.request import Request

    old_model = jl.mock.model(["old answer"], name="old")

    async def agent(run, question: str):
        handle = await run.llm(old_model, [jl.system("old sys"), jl.user(question)])
        return run.reveal(handle)["text"]

    db = tmp_path / "runs.db"
    recorded = await jl.start(agent, "old q", run_id="p-src", journal=db)
    assert recorded.status == "completed"

    new_model = jl.mock.model(["new answer"], name="new")
    server = create_server(journal=db, agent=agent, model=new_model, playground_budget_usd=0.05, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"

    def post(path, body, headers=None):
        req = Request(
            f"{base}{path}",
            data=json.dumps(body).encode(),
            headers={"content-type": "application/json", **(headers or {})},
            method="POST",
        )
        try:
            with urlopen(req) as resp:
                return resp.status, json.loads(resp.read())
        except HTTPError as exc:
            return exc.code, json.loads(exc.read())

    try:
        html = urlopen(f"{base}/").read().decode()
        assert "pgRun" in html and "/api/playground" in html
        health = json.loads(urlopen(f"{base}/api/health").read())
        assert health == {"ok": True, "playground": True, "journal": True, "approvals": False, "online_evals": False}
        status, report = post(
            "/api/playground",
            {"run_id": "p-src", "prompt": "new q", "system": "new sys"},
        )
        assert status == 200, report
        assert report["status"] == "completed" and report["value"] == "new answer"
        assert report["old"]["output"] == "old answer" and report["changed"]["output"] is True
        assert report["new_run_id"] != "p-src"
        assert new_model.calls[0]["messages"][0] == {"role": "system", "content": "new sys"}
        assert new_model.calls[0]["messages"][-1] == {"role": "user", "content": "new q"}
        # The new run was recorded in the same journal.
        entries = jl.journal.entries(report["new_run_id"], journal=db)
        assert entries[0]["kind"] == "run_started"
        # Validation and cross-origin guards.
        status, err = post("/api/playground", {"prompt": "no run"})
        assert status == 400 and "run_id" in err["error"]
        status, err = post("/api/playground", {"run_id": "p-src"}, headers={"origin": "http://evil.example"})
        assert status == 403 and "cross-origin" in err["error"]
    finally:
        server.shutdown()
        server.server_close()

    # Without --agent, playground is disabled and health says so.
    plain = create_server(journal=db, port=0)
    thread = threading.Thread(target=plain.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{plain.server_address[1]}"
    try:
        assert json.loads(urlopen(f"{base}/api/health").read())["playground"] is False
        req = Request(
            f"{base}/api/playground",
            data=json.dumps({"run_id": "p-src"}).encode(),
            headers={"content-type": "application/json"},
            method="POST",
        )
        try:
            urlopen(req)
            raise AssertionError("playground should be disabled without --agent")
        except HTTPError as exc:
            assert exc.code == 503
    finally:
        plain.shutdown()
        plain.server_close()


async def test_devtools_datasets_api_and_eval_run(tmp_path):
    from urllib.error import HTTPError
    from urllib.request import Request

    db = tmp_path / "runs.db"

    @jl.tool(effect="read_only")
    def lookup(q: str) -> str:
        return f"result:{q}"

    async def agent(run, q: str):
        return run.reveal(await run.call(lookup, q=q))

    await jl.start(agent, "ok", run_id="ds-good", journal=db)
    cases = tmp_path / "cases.json"
    cases.write_text(
        json.dumps(
            {
                "name": "smoke-ds",
                "cases": [
                    {"id": "c1", "run_id": "ds-good", "expect": {"status": "completed", "tools_include": ["lookup"]}},
                    {"id": "c2", "run_id": "ds-good", "expect": {"status": "failed"}},
                ],
            }
        )
    )
    server = create_server(journal=db, datasets=[cases], port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"

    def post(path, body, headers=None):
        req = Request(
            f"{base}{path}",
            data=json.dumps(body).encode(),
            headers={"content-type": "application/json", **(headers or {})},
            method="POST",
        )
        try:
            with urlopen(req) as resp:
                return resp.status, json.loads(resp.read())
        except HTTPError as exc:
            return exc.code, json.loads(exc.read())

    try:
        health = json.loads(urlopen(f"{base}/api/health").read())
        assert health["journal"] is True
        html = urlopen(f"{base}/").read().decode()
        assert "tabDatasets" in html and "renderDataset" in html and "/api/datasets/run" in html
        data = json.loads(urlopen(f"{base}/api/datasets").read())
        assert len(data["datasets"]) == 1
        ds = data["datasets"][0]
        assert ds["name"] == "smoke-ds" and ds["total"] == 2 and len(ds["cases"]) == 2
        status, report = post("/api/datasets/run", {"path": ds["path"]})
        assert status == 200, report
        assert report["name"] == "smoke-ds" and report["total"] == 2 and report["passed"] == 1 and report["failed"] == 1
        # Only configured dataset paths are accepted, never arbitrary files.
        status, err = post("/api/datasets/run", {"path": "/etc/passwd"})
        assert status == 404 and "not configured" in err["error"]
        status, err = post("/api/datasets/run", {"path": ds["path"]}, headers={"origin": "http://evil.example"})
        assert status == 403 and "cross-origin" in err["error"]
        # Without dataset config, the API is empty and invalid paths still reject.
        plain = create_server(journal=db, port=0)
        thread2 = threading.Thread(target=plain.serve_forever, daemon=True)
        thread2.start()
        base2 = f"http://127.0.0.1:{plain.server_address[1]}"
        try:
            assert json.loads(urlopen(f"{base2}/api/datasets").read())["datasets"] == []
        finally:
            plain.shutdown()
            plain.server_close()
    finally:
        server.shutdown()
        server.server_close()


def test_devtools_approvals_proxy_is_server_side_and_same_origin(tmp_path):
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    from urllib.error import HTTPError
    from urllib.request import Request

    calls = []

    class FakeGateway(BaseHTTPRequestHandler):
        def log_message(self, fmt, *args):
            return

        def _reply(self, value, status=200):
            body = json.dumps(value).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            calls.append(("GET", self.path, self.headers.get("Authorization"), None))
            if self.path.startswith("/jackline/v1/admin/approvals/approval-1"):
                self._reply(
                    {
                        "approval": {"id": "approval-1", "tool": "refund_order", "status": "pending"},
                        "votes": [],
                        "escalations": [],
                        "audit": [],
                        "required_approvals": 1,
                    }
                )
                return
            self._reply(
                {
                    "pending": [{"id": "approval-1", "tool": "refund_order", "status": "pending"}],
                    "recent": [],
                    "required_approvals": 1,
                }
            )

        def do_POST(self):
            length = int(self.headers.get("content-length") or 0)
            body = json.loads(self.rfile.read(length) or b"{}")
            calls.append(("POST", self.path, self.headers.get("Authorization"), body))
            if self.path.endswith("/approve"):
                self._reply({"id": "approval-1", "status": "approved", "by": "alice"})
            else:
                self._reply({"error": {"message": "not pending"}}, 404)

    gateway = ThreadingHTTPServer(("127.0.0.1", 0), FakeGateway)
    gateway_thread = threading.Thread(target=gateway.serve_forever, daemon=True)
    gateway_thread.start()
    gateway_url = f"http://127.0.0.1:{gateway.server_address[1]}"
    env_name = "JLTEST_DEVTOOLS_GATEWAY_ADMIN_KEY"
    import os

    os.environ[env_name] = "secret-admin-key"
    server = create_server(
        journal=tmp_path / "runs.db",
        port=0,
        gateway_url=gateway_url,
        admin_key_env=env_name,
    )
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"

    def post(path, body, headers=None):
        req = Request(
            f"{base}{path}",
            data=json.dumps(body).encode(),
            headers={"content-type": "application/json", **(headers or {})},
            method="POST",
        )
        try:
            with urlopen(req) as resp:
                return resp.status, json.loads(resp.read())
        except HTTPError as exc:
            return exc.code, json.loads(exc.read())

    try:
        health = json.loads(urlopen(f"{base}/api/health").read())
        assert health["approvals"] is True
        html = urlopen(f"{base}/").read().decode()
        assert "tabApprovals" in html and "renderApprovals" in html and "/api/approvals/" in html
        # GET list forwards the query string and adds the admin key server-side.
        data = json.loads(urlopen(f"{base}/api/approvals?status=pending&tool=refund_order").read())
        assert data["pending"][0]["id"] == "approval-1"
        assert calls[-1][0] == "GET"
        assert calls[-1][1] == "/jackline/v1/admin/approvals?status=pending&tool=refund_order"
        assert calls[-1][2] == "Bearer secret-admin-key"
        # Detail endpoint.
        detail = json.loads(urlopen(f"{base}/api/approvals/approval-1").read())
        assert detail["approval"]["id"] == "approval-1"
        assert calls[-1][1] == "/jackline/v1/admin/approvals/approval-1"
        # Same-origin POST proxies body and returns gateway status/body.
        status, result = post("/api/approvals/approval-1/approve", {"reason": "ok"})
        assert status == 200 and result["status"] == "approved"
        assert calls[-1][:2] == ("POST", "/jackline/v1/admin/approvals/approval-1/approve")
        assert calls[-1][2] == "Bearer secret-admin-key"
        assert calls[-1][3] == {"reason": "ok"}
        # Cross-origin writes are rejected before reaching the gateway.
        before = len(calls)
        status, err = post(
            "/api/approvals/approval-1/deny",
            {},
            headers={"origin": "http://evil.example"},
        )
        assert status == 403 and "cross-origin" in err["error"]
        assert len(calls) == before
        # Gateway errors are relayed.
        status, err = post("/api/approvals/missing/deny", {})
        assert status == 404 and "not pending" in err["error"]["message"]
        # The admin secret never appears in response bodies.
        raw = urlopen(f"{base}/api/approvals").read().decode()
        assert "secret-admin-key" not in raw
    finally:
        server.shutdown()
        server.server_close()
        gateway.shutdown()
        gateway.server_close()
        os.environ.pop(env_name, None)

    # Without gateway configuration the UI still works and the queue is disabled.
    plain = create_server(journal=tmp_path / "runs.db", port=0)
    thread = threading.Thread(target=plain.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{plain.server_address[1]}"
    try:
        assert json.loads(urlopen(f"{base}/api/health").read())["approvals"] is False
        data = json.loads(urlopen(f"{base}/api/approvals").read())
        assert data["configured"] is False and data["pending"] == []
        req = Request(
            f"{base}/api/approvals/approval-1/approve",
            data=b"{}",
            headers={"content-type": "application/json"},
            method="POST",
        )
        try:
            urlopen(req)
            raise AssertionError("disabled approvals proxy should return 503")
        except HTTPError as exc:
            assert exc.code == 503
    finally:
        plain.shutdown()
        plain.server_close()


def test_devtools_rejects_non_loopback_host_headers_and_cleartext_gateway_urls(tmp_path):
    import socket

    import pytest

    from jackline.devtools import create_server

    with pytest.raises(ValueError):
        create_server(port=0, gateway_url="http://gateway.internal:8080")
    server = create_server(journal=tmp_path / "runs.db", port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    port = server.server_address[1]
    try:

        def raw(host):
            with socket.create_connection(("127.0.0.1", port), timeout=2) as sock:
                request = f"GET /api/health HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
                sock.sendall(request.encode())
                chunks = []
                while True:
                    data = sock.recv(4096)
                    if not data:
                        break
                    chunks.append(data)
            return b"".join(chunks)

        # A DNS-rebinding page sends its own hostname as Host.
        assert b"403" in raw("evil.example").split(b"\r\n", 1)[0]
        assert b"403" in raw("localhost:1").split(b"\r\n", 1)[0]
        assert b"200" in raw(f"127.0.0.1:{port}").split(b"\r\n", 1)[0]
    finally:
        server.shutdown()
        server.server_close()


async def test_devtools_promotes_a_trace_run_into_a_versioned_dataset(tmp_path):
    from urllib.error import HTTPError
    from urllib.request import Request

    db = tmp_path / "runs.db"

    @jl.tool(effect="read_only")
    def lookup(q: str) -> str:
        return f"result:{q}"

    async def agent(run, q: str):
        return run.reveal(await run.call(lookup, q=q))

    await jl.start(agent, "ok", run_id="promote-run", journal=db)
    dataset_file = tmp_path / "cases.json"
    jl.evals.save_dataset(
        dataset_file,
        [{"id": "existing", "run_id": "promote-run", "expect": {"status": "completed"}}],
        name="smoke",
        metadata={"owner": "qa"},
    )
    before = jl.evals.load_dataset(dataset_file)
    server = create_server(journal=db, datasets=[dataset_file], port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"

    def post(path, body, headers=None):
        req = Request(
            f"{base}{path}",
            data=json.dumps(body).encode(),
            headers={"content-type": "application/json", **(headers or {})},
            method="POST",
        )
        try:
            with urlopen(req) as resp:
                return resp.status, json.loads(resp.read())
        except HTTPError as exc:
            return exc.code, json.loads(exc.read())

    try:
        html = urlopen(f"{base}/").read().decode()
        assert "/api/datasets/promote" in html and "promoteDataset" in html
        ds_path = str(dataset_file.resolve())
        status, err = post(
            "/api/datasets/promote",
            {"path": ds_path, "run_id": "promote-run", "id": "new-case"},
            headers={"origin": "http://evil.example"},
        )
        assert status == 403 and "cross-origin" in err["error"]
        status, err = post("/api/datasets/promote", {"path": "/etc/passwd", "run_id": "promote-run"})
        assert status == 404 and "not configured" in err["error"]
        status, err = post("/api/datasets/promote", {"path": ds_path, "run_id": "missing-run"})
        assert status == 404 and "not in this journal" in err["error"]
        status, err = post("/api/datasets/promote", {"path": ds_path, "run_id": "promote-run", "id": "existing"})
        assert status == 409 and "already has a case" in err["error"]
        status, err = post(
            "/api/datasets/promote",
            {"path": ds_path, "run_id": "promote-run", "id": "bad", "expect": ["not", "an", "object"]},
        )
        assert status == 400 and "expect must be an object" in err["error"]
        status, result = post(
            "/api/datasets/promote",
            {
                "path": ds_path,
                "run_id": "promote-run",
                "id": "promoted",
                "expect": {"status": "completed", "result_not_contains": ["secret"], "tools_only": ["lookup"]},
                "annotation": {"source": "devtools"},
            },
        )
        assert status == 200, result
        assert result["ok"] is True and result["total"] == 2
        after = jl.evals.load_dataset(dataset_file)
        assert after["name"] == "smoke" and after["metadata"] == {"owner": "qa"}
        assert after["version"] != before["version"]
        assert [c["id"] for c in after["cases"]] == ["existing", "promoted"]
        assert after["cases"][1]["expect"]["tools_only"] == ["lookup"]
        assert after["cases"][1]["annotation"] == {"source": "devtools"}
        # The promoted dataset still runs through the existing eval API.
        status, report = post("/api/datasets/run", {"path": ds_path})
        assert status == 200 and report["passed"] == 2, report
    finally:
        server.shutdown()
        server.server_close()


def test_devtools_trace_filters_and_annotation_eval_overlay(tmp_path):
    trace_file = tmp_path / "traces.jsonl"
    journal = tmp_path / "runs.db"
    annotations = tmp_path / "ann.jsonl"
    report = tmp_path / "eval.json"
    jl.telemetry.configure(trace_file)
    spans = [
        {
            "trace_id": "t-good",
            "span_id": "s1",
            "parent_span_id": None,
            "name": "agent good",
            "kind": "AGENT",
            "start_ms": 1000,
            "end_ms": 1200,
            "duration_ms": 200,
            "status": "OK",
            "run_id": "run-good",
            "input": {},
            "output": {},
            "attributes": {},
        },
        {
            "trace_id": "t-good",
            "span_id": "s2",
            "parent_span_id": "s1",
            "name": "tool good",
            "kind": "TOOL",
            "start_ms": 1050,
            "end_ms": 1100,
            "duration_ms": 50,
            "status": "OK",
            "run_id": "run-good",
            "input": {},
            "output": {},
            "attributes": {"tool.name": "lookup"},
        },
        {
            "trace_id": "t-bad",
            "span_id": "s3",
            "parent_span_id": None,
            "name": "agent bad",
            "kind": "AGENT",
            "start_ms": 2000,
            "end_ms": 2300,
            "duration_ms": 300,
            "status": "ERROR",
            "error": "tool refused",
            "run_id": "run-bad",
            "input": {},
            "output": {},
            "attributes": {"llm.model_name": "gpt-test"},
        },
        {
            "trace_id": "t-bad",
            "span_id": "s4",
            "parent_span_id": "s3",
            "name": "refund",
            "kind": "TOOL",
            "start_ms": 2100,
            "end_ms": 2200,
            "duration_ms": 100,
            "status": "ERROR",
            "error": "blocked",
            "run_id": "run-bad",
            "input": {},
            "output": {},
            "attributes": {"tool.name": "refund_order", "jackline.tool_blocked": True},
        },
    ]
    trace_file.write_text("\n".join(json.dumps(s) for s in spans) + "\n")
    jl.annotations.add(
        str(annotations), target="run", target_id="run-bad", label="bad", note="injection", run_id="run-bad"
    )
    report.write_text(
        json.dumps(
            {
                "name": "smoke",
                "passed": 0,
                "failed": 1,
                "cases": [{"id": "bad-case", "run_id": "run-bad", "passed": False}],
            }
        )
    )
    server = create_server(journal=journal, traces=trace_file, annotations=annotations, evals=[report], port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        html = urlopen(f"{base}/").read().decode()
        assert "traceFilter" in html and "eval-fail" in html and "annotation_labels" in html
        all_data = json.loads(urlopen(f"{base}/api/traces").read())
        assert all_data["total"] == 2 and all_data["matching"] == 2
        bad = next(t for t in all_data["traces"] if t["trace_id"] == "t-bad")
        assert bad["annotation_labels"] == ["bad"] and bad["annotation_count"] == 1
        assert bad["eval_failed"] == 1 and bad["eval_reports"] == ["smoke"]
        good = next(t for t in all_data["traces"] if t["trace_id"] == "t-good")
        assert good["annotation_labels"] == [] and good["eval_failed"] == 0

        def traces(query):
            return json.loads(urlopen(f"{base}/api/traces?{query}").read())

        assert [t["trace_id"] for t in traces("status=error")["traces"]] == ["t-bad"]
        assert [t["trace_id"] for t in traces("status=ok")["traces"]] == ["t-good"]
        assert [t["trace_id"] for t in traces("tool=refund_order")["traces"]] == ["t-bad"]
        assert [t["trace_id"] for t in traces("annotation=bad")["traces"]] == ["t-bad"]
        assert [t["trace_id"] for t in traces("annotated=1")["traces"]] == ["t-bad"]
        assert [t["trace_id"] for t in traces("eval=fail")["traces"]] == ["t-bad"]
        assert [t["trace_id"] for t in traces("eval=pass")["traces"]] == []
        assert [t["trace_id"] for t in traces("q=gpt-test")["traces"]] == ["t-bad"]
        detail = json.loads(urlopen(f"{base}/api/traces/t-bad").read())
        assert detail["annotation_labels"] == ["bad"] and detail["eval_failed"] == 1
    finally:
        server.shutdown()
        server.server_close()
        jl.telemetry.reset()
