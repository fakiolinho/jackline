"""Online eval guardrails: sampling, checks, judges, idempotence, alerts and CLI."""

from __future__ import annotations

import hashlib
import hmac
import json
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path

import jackline as jl


async def _record_runs(db: Path) -> None:
    @jl.tool(effect="read_only")
    def lookup(order_id: str) -> dict:
        return {"id": order_id, "total": 42.5}

    @jl.tool(effect="irreversible")
    def refund(order_id: str, amount: float) -> str:
        return "refunded"

    async def good(run: jl.Run):
        return run.reveal(await run.call(lookup, order_id="1042"))

    await jl.start(good, run_id="good-run", journal=db)

    async def blocked(run: jl.Run):
        run.reveal(await run.call(lookup, order_id="1"))
        await run.call(refund, order_id="1", amount=1.0)

    await jl.start(blocked, run_id="blocked-run", journal=db, policy=jl.Policy([jl.requires_trusted("refund")]))

    async def bad(run: jl.Run):
        run.reveal(await run.call(lookup, order_id="2"))
        raise RuntimeError("model failed")

    await jl.start(bad, run_id="bad-run", journal=db)


def _rules_file(tmp_path: Path) -> Path:
    path = tmp_path / "online-rules.json"
    path.write_text(
        json.dumps(
            {
                "name": "support-prod",
                "alerts": {"window": 2, "min_samples": 2, "max_failure_rate": 0.4, "on_failure": True},
                "rules": [
                    {
                        "id": "quality",
                        "sample_rate": 1.0,
                        "when": {"status": ["completed", "failed"]},
                        "expect": {"status": "completed", "refused": False},
                    },
                    {
                        "id": "refusal",
                        "sample_rate": 1.0,
                        "when": {"refused": True},
                        "expect": {"status": "failed", "refused": True},
                    },
                    {"id": "never", "sample_rate": 0, "expect": {"status": "completed"}},
                ],
            }
        )
    )
    return path


async def test_online_eval_rules_are_sampled_idempotent_and_cli_runs_once(tmp_path):
    db = tmp_path / "runs.db"
    await _record_runs(db)
    rules_path = _rules_file(tmp_path)
    rules = jl.online_evals.load_rules(rules_path)
    assert rules["name"] == "support-prod"
    assert [r["id"] for r in rules["rules"]] == ["quality", "refusal", "never"]

    out = tmp_path / "online.jsonl"
    records = jl.online_evals.run_once(rules, journal=db, out=out)
    # quality passes once and fails twice (blocked/bad); refusal passes on the blocked run.
    assert len(records) == 4
    by_key = {(r["rule_id"], r["run_id"]): r for r in records}
    assert by_key[("quality", "good-run")]["passed"] is True
    assert by_key[("quality", "blocked-run")]["passed"] is False
    assert by_key[("quality", "bad-run")]["passed"] is False
    assert by_key[("refusal", "blocked-run")]["passed"] is True
    assert by_key[("refusal", "blocked-run")]["checks"] == [
        {"name": "status", "passed": True, "detail": "failed (expected failed)"},
        {"name": "refused", "passed": True, "detail": "True (expected True)"},
    ]
    assert ("never", "good-run") not in by_key
    assert all(r["type"] == "jackline.online_eval/1" for r in records)
    lines = [json.loads(line) for line in out.read_text().splitlines()]
    assert len(lines) == 4

    # Existing results are not re-evaluated, so repeat passes and new runs are idempotent.
    assert jl.online_evals.run_once(rules, journal=db, out=out) == []

    # CLI one-shot mode prints JSON and exits 1 when a new evaluation failed.
    cli_out = tmp_path / "cli-online.jsonl"
    res = subprocess.run(
        [
            sys.executable,
            "-m",
            "jackline.cli",
            "--journal",
            str(db),
            "--json",
            "online-evals",
            "--rules",
            str(rules_path),
            "--out",
            str(cli_out),
            "--once",
        ],
        capture_output=True,
        text=True,
    )
    assert res.returncode == 1, res.stdout + res.stderr
    parsed = json.loads(res.stdout)
    assert len(parsed) == 4
    assert any(r["passed"] is False for r in parsed)
    assert len(cli_out.read_text().splitlines()) == 4

    res = subprocess.run(
        [
            sys.executable,
            "-m",
            "jackline.cli",
            "--journal",
            str(db),
            "--json",
            "online-evals",
            "--rules",
            str(rules_path),
            "--out",
            str(cli_out),
            "--once",
        ],
        capture_output=True,
        text=True,
    )
    assert res.returncode == 0, res.stdout + res.stderr
    assert json.loads(res.stdout) == []
    # Last line/record in store stays valid JSONL.
    assert json.loads(cli_out.read_text().splitlines()[-1])["type"] == "jackline.online_eval/1"


async def test_online_eval_judge_and_signed_failure_regression_alerts(tmp_path):
    db = tmp_path / "runs.db"
    await _record_runs(db)
    # Judge only runs on the completed run here; tiny hard budget is enforced by llm_judge.
    model = jl.mock.model([json.dumps({"pass": True, "reason": "looks good"})], name="judge")
    rules = {
        "name": "judged",
        "rules": [
            {
                "id": "completed",
                "sample_rate": 1.0,
                "when": {"status": ["completed"]},
                "expect": {"status": "completed"},
                "judge": True,
            }
        ],
    }
    records = jl.online_evals.run_once(
        rules,
        journal=db,
        run_ids=["good-run"],
        judge=jl.evals.llm_judge(model, "Pass when the run completed."),
    )
    assert len(records) == 1 and records[0]["passed"] is True
    assert records[0]["checks"][-1] == {"name": "judge", "passed": True, "detail": "looks good"}
    assert len(model.calls) == 1
    # A rule with judge=false runs only code checks even when a judge is supplied.
    model2 = jl.mock.model([], name="unused")
    rules["rules"][0]["judge"] = False
    records2 = jl.online_evals.run_once(
        rules, journal=db, run_ids=["good-run"], judge=jl.evals.llm_judge(model2, "unused")
    )
    assert len(records2) == 1  # status=completed filter excludes the failed runs
    assert [c["name"] for c in records2[0]["checks"]] == ["status"]
    assert model2.calls == []

    # Local webhook captures both quality_eval_failed and quality_regression.
    captured: list[tuple[dict, str]] = []

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format, *args):
            return

        def do_POST(self):
            length = int(self.headers.get("content-length") or 0)
            body = self.rfile.read(length)
            captured.append((json.loads(body), self.headers.get("x-jackline-signature") or ""))
            self.send_response(200)
            self.end_headers()

    server = HTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    alert_url = f"http://127.0.0.1:{server.server_port}/alerts"
    alert_secret = "online-secret"
    alert_rules = {
        "name": "alerts",
        "alerts": {"window": 2, "min_samples": 2, "max_failure_rate": 0.4, "on_failure": True},
        "rules": [
            {
                "id": "status",
                "sample_rate": 1.0,
                "when": {"status": ["completed", "failed"]},
                "expect": {"status": "completed"},
            }
        ],
    }
    out = tmp_path / "alerts.jsonl"
    records = jl.online_evals.run_once(
        alert_rules,
        journal=db,
        out=out,
        run_ids=["good-run", "good-run", "bad-run"],
        alert_url=alert_url,
        alert_secret=alert_secret,
    )
    # The same run id is only evaluated once even if passed twice in run_ids.
    assert len(records) == 2
    server.shutdown()
    server.server_close()
    # Re-run with ordering that crosses the window threshold: good, good, bad.
    server = HTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    alert_url = f"http://127.0.0.1:{server.server_port}/alerts"
    out2 = tmp_path / "alerts2.jsonl"
    # Use a second journal with ordered pass/pass/fail runs.
    db2 = tmp_path / "ordered.db"
    await _record_runs(db2)

    @jl.tool(effect="read_only")
    def lookup_two(order_id: str) -> dict:
        return {"id": order_id, "total": 42.5}

    async def good_two(run: jl.Run):
        return run.reveal(await run.call(lookup_two, order_id="1043"))

    await jl.start(good_two, run_id="good-two", journal=db2)
    records = jl.online_evals.run_once(
        alert_rules,
        journal=db2,
        out=out2,
        run_ids=["good-run", "good-two", "bad-run"],
        alert_url=alert_url,
        alert_secret=alert_secret,
    )
    server.shutdown()
    server.server_close()
    events = [e for e, _ in captured]
    assert any(e["event"] == "quality_eval_failed" and e["run_id"] == "bad-run" for e in events), events
    reg = [e for e in events if e["event"] == "quality_regression"]
    assert len(reg) == 1, events
    assert reg[0]["samples"] == 2 and reg[0]["failed"] == 1
    assert reg[0]["failure_rate"] == 0.5 and reg[0]["max_failure_rate"] == 0.4
    assert "value" not in reg[0] and "checks" not in reg[0]
    expected_sig = (
        "sha256="
        + hmac.new(
            alert_secret.encode(),
            json.dumps(events[0], ensure_ascii=False, separators=(",", ":")).encode(),
            hashlib.sha256,
        ).hexdigest()
    )
    assert captured[0][1] == expected_sig


def test_online_eval_rules_validation(tmp_path):
    good = {"rules": [{"id": "r", "expect": {"status": "completed"}}]}
    assert jl.online_evals.load_rules(_write(tmp_path / "ok.json", good))["rules"][0]["sample_rate"] == 1.0
    for bad in [
        {},
        {"rules": []},
        {"rules": [{"id": "r"}]},
        {"rules": [{"id": "r", "sample_rate": 2, "expect": {"status": "completed"}}]},
        {"rules": [{"id": "r", "when": {"bogus": 1}, "expect": {"status": "completed"}}]},
        {"rules": [{"id": "r", "expect": {"status": "completed"}}, {"id": "r", "expect": {"status": "failed"}}]},
        {"rules": [{"id": "r", "expect": {"status": "completed"}}], "alerts": {"max_failure_rate": 2}},
    ]:
        try:
            jl.online_evals.load_rules(_write(tmp_path / "bad.json", bad))
        except ValueError:
            continue
        raise AssertionError(f"should reject {bad}")


def _write(path: Path, value) -> Path:
    path.write_text(json.dumps(value))
    return path


def test_devtools_online_eval_api_and_ui(tmp_path):
    import threading
    from urllib.request import urlopen

    from jackline.devtools import create_server

    online = tmp_path / "online.jsonl"
    online.write_text(
        "\n".join(
            [
                json.dumps(
                    {
                        "type": "jackline.online_eval/1",
                        "rule_set": "support",
                        "rule_id": "quality",
                        "run_id": "r1",
                        "passed": True,
                        "checks": [],
                        "at_ms": 1000,
                    }
                ),
                json.dumps(
                    {
                        "type": "jackline.online_eval/1",
                        "rule_set": "support",
                        "rule_id": "quality",
                        "run_id": "r2",
                        "passed": False,
                        "checks": [{"name": "status", "passed": False, "detail": "failed"}],
                        "at_ms": 2000,
                    }
                ),
                json.dumps({"type": "something-else"}),
            ]
        )
        + "\n"
    )
    server = create_server(journal=tmp_path / "runs.db", traces=tmp_path / "traces.jsonl", online_evals=online, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        html = urlopen(f"{base}/").read().decode()
        assert "tabOnlineEvals" in html and "/api/online-evals" in html and "renderOnlineEvals" in html
        data = json.loads(urlopen(f"{base}/api/online-evals").read())
        assert data["total"] == 2 and data["files"] == [str(online)]
        assert data["rules"] == [
            {
                "rule_set": "support",
                "rule_id": "quality",
                "total": 2,
                "passed": 1,
                "failed": 1,
                "last_at_ms": 2000,
                "last_run_id": "r2",
                "pass_rate": 0.5,
            }
        ]
        assert [r["run_id"] for r in data["records"]] == ["r2", "r1"]
        health = json.loads(urlopen(f"{base}/api/health").read())
        assert health["online_evals"] is True
    finally:
        server.shutdown()
        server.server_close()
