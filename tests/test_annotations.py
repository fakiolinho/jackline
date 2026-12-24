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
    finally:
        server.shutdown()
        server.server_close()
