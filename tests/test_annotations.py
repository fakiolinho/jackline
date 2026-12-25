"""Local human feedback annotations for runs and spans."""

from __future__ import annotations

import json
import subprocess
import sys
import threading
from pathlib import Path
from urllib.request import Request, urlopen

import jackline as jl
from jackline.devtools import create_server


def _cli(*args: str, cwd: Path) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, "-m", "jackline.cli", *args], capture_output=True, text=True, cwd=cwd)


def test_annotation_store_and_cli(tmp_path):
    db = tmp_path / "runs.db"
    path = tmp_path / "notes.jsonl"
    first = jl.annotations.add(path, target="run", target_id="r1", label="good", note="nice", author="alice")
    assert first["run_id"] == "r1" and first["id"].startswith("ann-")
    second = jl.annotations.add(
        path,
        target="span",
        target_id="span-1",
        label="bad",
        note="retrieval missed",
        run_id="r1",
        trace_id="trace-1",
        tags=["retrieval"],
    )
    assert second["span_id"] == "span-1"
    assert [a["id"] for a in jl.annotations.all(path)] == [first["id"], second["id"]]
    assert [a["id"] for a in jl.annotations.all(path, run_id="r1", span_id="span-1")] == [second["id"]]
    assert [a["id"] for a in jl.annotations.all(path, label="good")] == [first["id"]]
    try:
        jl.annotations.add(path, target="bogus", target_id="x", label="good")
        raise AssertionError("bad target should fail")
    except ValueError:
        pass

    notes = tmp_path / "cli-notes.jsonl"
    out = _cli(
        "--journal",
        str(db),
        "annotate",
        "run-1",
        "--annotations",
        str(notes),
        "--label",
        "needs-review",
        "--note",
        "check refund",
        "--span",
        "span-9",
        "--trace",
        "trace-9",
        cwd=tmp_path,
    )
    assert out.returncode == 0, out.stderr
    assert "ann-" in out.stdout and "needs-review" in out.stdout
    listed = _cli(
        "--journal", str(db), "--json", "annotations", "--annotations", str(notes), "--run", "run-1", cwd=tmp_path
    )
    assert listed.returncode == 0, listed.stderr
    rows = json.loads(listed.stdout)
    assert len(rows) == 1 and rows[0]["span_id"] == "span-9" and rows[0]["note"] == "check refund"
    text = _cli(
        "--journal", str(db), "annotations", "--annotations", str(notes), "--label", "needs-review", cwd=tmp_path
    )
    assert "span-9 [needs-review]" in text.stdout


def test_devtools_annotations_api_and_ui(tmp_path):
    db = tmp_path / "runs.db"
    traces = tmp_path / "traces.jsonl"
    traces.write_text("")
    notes = tmp_path / "ann.jsonl"
    server = create_server(journal=db, traces=traces, annotations=notes, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        html = urlopen(f"{base}/").read().decode()
        assert "annotationPanel" in html and "loadAnnotations" in html
        body = json.dumps(
            {
                "target": "span",
                "target_id": "sp-1",
                "run_id": "r1",
                "span_id": "sp-1",
                "trace_id": "t1",
                "label": "good",
                "note": "works",
            }
        ).encode()
        req = Request(f"{base}/api/annotations", data=body, headers={"content-type": "application/json"}, method="POST")
        created = json.loads(urlopen(req).read())
        assert created["label"] == "good" and created["span_id"] == "sp-1"
        got = json.loads(urlopen(f"{base}/api/annotations?span_id=sp-1").read())
        assert len(got["annotations"]) == 1 and got["annotations"][0]["note"] == "works"
        none = json.loads(urlopen(f"{base}/api/annotations?label=bad").read())
        assert none["annotations"] == []
        bad = Request(
            f"{base}/api/annotations",
            data=json.dumps({"target": "span", "target_id": "sp-1", "label": ""}).encode(),
            headers={"content-type": "application/json"},
            method="POST",
        )
        try:
            urlopen(bad)
            raise AssertionError("empty label should be rejected")
        except Exception as exc:  # urllib raises HTTPError with code 400
            assert getattr(exc, "code", None) == 400
        cross = Request(
            f"{base}/api/annotations",
            data=json.dumps({"target": "span", "target_id": "sp-1", "label": "good"}).encode(),
            headers={"content-type": "application/json", "origin": "http://evil.example"},
            method="POST",
        )
        try:
            urlopen(cross)
            raise AssertionError("cross-origin POST should be rejected")
        except Exception as exc:
            assert getattr(exc, "code", None) == 403
    finally:
        server.shutdown()
        server.server_close()


def test_annotation_filters_and_promotion(tmp_path):
    import jackline as jl

    async def make_runs():
        @jl.tool(effect="read_only")
        def search(q: str) -> str:
            return "result"

        async def agent(run, q: str):
            h = await run.call(search, q=q)
            return run.reveal(h)

        db = tmp_path / "runs.db"
        await jl.start(agent, "hello", run_id="good-run", journal=db)
        return db

    import asyncio

    db = asyncio.run(make_runs())
    notes = tmp_path / "notes.jsonl"
    jl.annotations.add(
        notes,
        target="run",
        target_id="good-run",
        label="good",
        author="alice",
        tags=["regression", "search"],
    )
    jl.annotations.add(notes, target="run", target_id="bad-run", label="bad", author="alice", tags=["search"])
    jl.annotations.add(
        notes,
        target="run",
        target_id="good-run",
        label="needs-review",
        author="bob",
        tags=["expect:refused"],
    )
    assert [a["author"] for a in jl.annotations.all(notes, tag="search")] == ["alice", "alice"]
    assert [a["label"] for a in jl.annotations.all(notes, author="bob")] == ["needs-review"]

    out = _cli(
        "--journal",
        str(db),
        "annotations",
        "--annotations",
        str(notes),
        "--promote",
        str(tmp_path / "cases.json"),
        cwd=tmp_path,
    )
    assert out.returncode == 0, out.stderr
    dataset = json.loads((tmp_path / "cases.json").read_text())
    assert dataset["promoted"] == 2 and dataset["skipped"] == 1
    expect_by_id = {c["id"]: c["expect"] for c in dataset["cases"]}
    assert any(e.get("tools_include") == ["search"] and e.get("status") == "completed" for e in expect_by_id.values())
    assert {"refused": True} in expect_by_id.values()
    # The promoted dataset is directly usable by jackline eval.
    name, cases = jl.evals.load_cases(tmp_path / "cases.json")
    assert name == "cases"
    report = jl.evals.run_eval(cases, journal=db)
    assert report["passed"] == 1  # baseline case passes; expect:refused case fails on this run


def test_devtools_eval_reports_api_and_ui(tmp_path):
    traces = tmp_path / "traces.jsonl"
    traces.write_text("")
    report = tmp_path / "report.json"
    report.write_text(
        json.dumps(
            {
                "name": "nightly",
                "passed": 1,
                "failed": 1,
                "total": 2,
                "cases": [
                    {"id": "c1", "run_id": "r1", "passed": True, "status": "completed", "checks": []},
                    {
                        "id": "c2",
                        "run_id": "r2",
                        "passed": False,
                        "status": "completed",
                        "checks": [{"name": "status", "passed": False, "detail": "failed"}],
                    },
                ],
                "comparison": {"regressions": [{"id": "c2"}], "fixed": []},
            }
        )
    )
    server = create_server(journal=tmp_path / "runs.db", traces=traces, evals=report, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        html = urlopen(f"{base}/").read().decode()
        assert "tabEvals" in html and "/api/evals" in html and "renderEvalReport" in html
        data = json.loads(urlopen(f"{base}/api/evals").read())
        assert len(data["reports"]) == 1
        shown = data["reports"][0]
        assert shown["name"] == "nightly" and shown["failed"] == 1 and len(shown["cases"]) == 2
        assert shown["comparison"]["regressions"][0]["id"] == "c2"
    finally:
        server.shutdown()
        server.server_close()


def test_annotation_workflow_updates_filters_cli_and_devtools_api(tmp_path):
    path = tmp_path / "notes.jsonl"
    created = jl.annotations.add(path, target="run", target_id="r1", label="bad", note="review it", assignee="alice")
    assert created["status"] == "open" and created["assignee"] == "alice"
    updated = jl.annotations.update(path, created["id"], status="resolved", assignee="bob", actor="carol")
    assert updated["status"] == "resolved" and updated["assignee"] == "bob"
    assert updated["updated_by"] == "carol"
    # Append-only: the file has a create and an update record; reads materialize latest state.
    lines = [json.loads(line) for line in path.read_text().splitlines()]
    assert len(lines) == 2 and lines[1]["record"] == "annotation_update"
    rows = jl.annotations.all(path)
    assert len(rows) == 1 and rows[0]["status"] == "resolved" and rows[0]["assignee"] == "bob"
    assert [r["id"] for r in jl.annotations.all(path, status="resolved", assignee="bob")] == [created["id"]]
    assert jl.annotations.all(path, status="open") == []
    try:
        jl.annotations.update(path, created["id"], status="bogus")
        raise AssertionError("invalid status should fail")
    except ValueError:
        pass
    try:
        jl.annotations.update(path, "ann-missing", status="resolved")
        raise AssertionError("missing id should fail")
    except ValueError:
        pass

    db = tmp_path / "runs.db"
    notes = tmp_path / "cli-notes.jsonl"
    add = _cli(
        "--journal",
        str(db),
        "annotate",
        "run-1",
        "--annotations",
        str(notes),
        "--label",
        "needs-review",
        "--assignee",
        "alice",
        cwd=tmp_path,
    )
    assert add.returncode == 0, add.stderr
    ann_id = json.loads(
        _cli(
            "--journal",
            str(db),
            "--json",
            "annotate",
            "run-1",
            "--annotations",
            str(notes),
            "--label",
            "ok",
            cwd=tmp_path,
        ).stdout
    )["id"]
    upd = _cli(
        "--journal",
        str(db),
        "--json",
        "annotations",
        "--annotations",
        str(notes),
        "--update",
        ann_id,
        "--status",
        "resolved",
        "--assignee",
        "bob",
        "--actor",
        "carol",
        cwd=tmp_path,
    )
    assert upd.returncode == 0, upd.stderr
    data = json.loads(upd.stdout)
    assert data["status"] == "resolved" and data["assignee"] == "bob"
    filtered = _cli(
        "--journal",
        str(db),
        "--json",
        "annotations",
        "--annotations",
        str(notes),
        "--status",
        "resolved",
        "--assignee",
        "bob",
        cwd=tmp_path,
    )
    assert json.loads(filtered.stdout)[0]["id"] == ann_id

    # DevTools API/UI workflow update.
    traces = tmp_path / "traces.jsonl"
    traces.write_text("")
    server = create_server(journal=db, traces=traces, annotations=notes, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        req = Request(
            f"{base}/api/annotations/{ann_id}",
            data=json.dumps({"status": "in_progress", "assignee": "dana", "actor": "ui"}).encode(),
            headers={"content-type": "application/json"},
            method="POST",
        )
        result = json.loads(urlopen(req).read())
        assert result["status"] == "in_progress" and result["assignee"] == "dana"
        got = json.loads(urlopen(f"{base}/api/annotations?status=in_progress&assignee=dana").read())
        assert [a["id"] for a in got["annotations"]] == [ann_id]
        html = urlopen(f"{base}/").read().decode()
        assert "data-ann-status" in html and "data-ann-save" in html and "tabDatasets" in html
        assert "data-ann-comment" in html and "data-ann-comment-save" in html
        assert "data-ann-adjudicate" in html and "data-ann-adjudicate-save" in html
        assert "Inter-annotator:" in html and "adjudicated:" in html
    finally:
        server.shutdown()
        server.server_close()


def test_annotation_comments_and_bulk_updates(tmp_path):
    path = tmp_path / "notes.jsonl"
    first = jl.annotations.add(path, target="run", target_id="r1", label="bad", author="alice")
    second = jl.annotations.add(path, target="run", target_id="r2", label="bad", author="bob")
    cmt = jl.annotations.comment(path, first["id"], "Missing the refund total", author="sme")
    assert (
        cmt["id"].startswith("cmt-")
        and cmt["annotation_id"] == first["id"]
        and cmt["body"] == "Missing the refund total"
    )
    rows = {r["id"]: r for r in jl.annotations.all(path)}
    assert rows[first["id"]]["comments"] == [
        {
            "id": cmt["id"],
            "body": "Missing the refund total",
            "author": "sme",
            "created_at_ms": cmt["created_at_ms"],
        }
    ]
    assert rows[second["id"]]["comments"] == []
    try:
        jl.annotations.comment(path, first["id"], "")
        raise AssertionError("empty comment should fail")
    except ValueError:
        pass
    try:
        jl.annotations.comment(path, "ann-missing", "hi")
        raise AssertionError("missing id should fail")
    except ValueError:
        pass

    updated = jl.annotations.bulk_update(
        path, [first["id"], second["id"], first["id"]], status="in_progress", assignee="dana", actor="carol"
    )
    assert [r["id"] for r in updated] == [first["id"], second["id"]]
    assert all(r["status"] == "in_progress" and r["assignee"] == "dana" and r["updated_by"] == "carol" for r in updated)
    assert [r["id"] for r in jl.annotations.all(path, assignee="dana")] == [first["id"], second["id"]]
    assert jl.annotations.all(path, status="open") == []
    try:
        jl.annotations.bulk_update(path, [])
        raise AssertionError("empty bulk update should fail")
    except ValueError:
        pass
    try:
        jl.annotations.bulk_update(path, [first["id"], "ann-missing"], status="resolved")
        raise AssertionError("missing bulk id should fail")
    except ValueError:
        pass

    # CLI comment and bulk update, then DevTools comment API.
    db = tmp_path / "runs.db"
    out = _cli(
        "--journal",
        str(db),
        "--json",
        "annotations",
        "--annotations",
        str(path),
        "--comment",
        first["id"],
        "--text",
        "CLI note",
        "--actor",
        "bob",
        cwd=tmp_path,
    )
    assert out.returncode == 0, out.stderr
    assert json.loads(out.stdout)["body"] == "CLI note"
    out = _cli(
        "--journal",
        str(db),
        "--json",
        "annotations",
        "--annotations",
        str(path),
        "--bulk-update",
        first["id"],
        second["id"],
        "--status",
        "resolved",
        "--assignee",
        "erin",
        "--actor",
        "carol",
        cwd=tmp_path,
    )
    assert out.returncode == 0, out.stderr
    rows = json.loads(out.stdout)
    assert len(rows) == 2 and all(r["status"] == "resolved" and r["assignee"] == "erin" for r in rows)

    traces = tmp_path / "traces.jsonl"
    traces.write_text("")
    server = create_server(journal=db, traces=traces, annotations=path, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        req = Request(
            f"{base}/api/annotations/{first['id']}/comment",
            data=json.dumps({"text": "API note", "author": "ui"}).encode(),
            headers={"content-type": "application/json"},
            method="POST",
        )
        created = json.loads(urlopen(req).read())
        assert created["body"] == "API note" and created["author"] == "ui"
        got = json.loads(urlopen(f"{base}/api/annotations?run_id=r1").read())
        assert [c["body"] for c in got["annotations"][0]["comments"]] == [
            "Missing the refund total",
            "CLI note",
            "API note",
        ]
    finally:
        server.shutdown()
        server.server_close()


def test_annotation_agreement_adjudication_cli_and_api(tmp_path):
    path = tmp_path / "agree.jsonl"
    labels = {
        "alice": {"r1": "good", "r2": "good", "r3": "bad", "r4": "bad"},
        "bob": {"r1": "good", "r2": "good", "r3": "bad", "r4": "good"},
    }
    ids: dict[tuple[str, str], str] = {}
    for author, runs in labels.items():
        for run_id, label in runs.items():
            created = jl.annotations.add(path, target="run", target_id=run_id, label=label, author=author)
            ids[(author, run_id)] = created["id"]
    jl.annotations.add(path, target="run", target_id="r1", label="needs-review", author="carol")

    agreement = jl.annotations.agreement(path)
    assert agreement["type"] == "jackline-annotation-agreement/1"
    assert agreement["targets"] == 4 and agreement["raters"] == ["alice", "bob"]
    assert agreement["annotations_considered"] == 8 and agreement["skipped_annotations"] == 1
    pair = agreement["pairwise"][0]
    assert (pair["left"], pair["right"], pair["targets"]) == ("alice", "bob", 4)
    assert pair["agreement"] == 0.75 and pair["kappa"] == 0.5
    assert agreement["mean_agreement"] == 0.75 and agreement["mean_kappa"] == 0.5
    assert pair["disagreements"] == [{"target": "run", "target_id": "r4", "left_label": "bad", "right_label": "good"}]

    target_id = ids[("alice", "r4")]
    adjudicated = jl.annotations.adjudicate(path, target_id, "good", note="resolved by lead", author="lead")
    assert adjudicated["adjudicated_label"] == "good"
    assert adjudicated["adjudication_note"] == "resolved by lead"
    assert adjudicated["adjudicated_by"] == "lead"
    assert adjudicated["adjudication_id"].startswith("adj-")
    rows = {r["id"]: r for r in jl.annotations.all(path)}
    assert rows[target_id]["adjudicated_label"] == "good"
    assert rows[target_id]["label"] == "bad"  # original human label is preserved
    try:
        jl.annotations.adjudicate(path, target_id, "")
        raise AssertionError("empty adjudication label should fail")
    except ValueError:
        pass

    db = tmp_path / "runs.db"
    out = _cli(
        "--journal",
        str(db),
        "--json",
        "annotations",
        "--annotations",
        str(path),
        "--agreement",
        cwd=tmp_path,
    )
    assert out.returncode == 0, out.stderr
    assert json.loads(out.stdout)["mean_kappa"] == 0.5
    out = _cli(
        "--journal",
        str(db),
        "--json",
        "annotations",
        "--annotations",
        str(path),
        "--adjudicate",
        ids[("bob", "r4")],
        "--label",
        "good",
        "--note",
        "confirmed",
        "--actor",
        "lead",
        cwd=tmp_path,
    )
    assert out.returncode == 0, out.stderr
    assert json.loads(out.stdout)["adjudicated_label"] == "good"

    traces = tmp_path / "traces.jsonl"
    traces.write_text("")
    server = create_server(journal=db, traces=traces, annotations=path, port=0)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_address[1]}"
    try:
        req = Request(
            f"{base}/api/annotations/{ids[('alice', 'r4')]}/adjudicate",
            data=json.dumps({"label": "bad", "note": "API adjudication", "author": "api-lead"}).encode(),
            headers={"content-type": "application/json"},
            method="POST",
        )
        result = json.loads(urlopen(req).read())
        assert result["adjudicated_label"] == "bad" and result["adjudicated_by"] == "api-lead"
        got = json.loads(urlopen(f"{base}/api/annotations/agreement").read())
        assert got["type"] == "jackline-annotation-agreement/1"
        assert got["mean_kappa"] == 0.5
    finally:
        server.shutdown()
        server.server_close()
