"""Versioned prompt registry/tags and dataset prompt playground."""

from __future__ import annotations

import asyncio
import json
import subprocess
import sys
from pathlib import Path

import pytest

import jackline as jl
from jackline import prompts


async def _record(db: Path) -> None:
    @jl.tool(effect="read_only")
    def lookup(q: str) -> str:
        return f"result:{q}"

    async def agent(run: jl.Run):
        return run.reveal(await run.call(lookup, q="hello"))

    await jl.start(agent, run_id="prompt-run", journal=db)


def test_prompt_registry_versions_tags_and_render(tmp_path):
    store = tmp_path / "prompts.json"
    v1 = prompts.register(store, "support", "Answer {{question}} from {{value}}", tags=["staging"], note="first")
    assert v1["id"] == "v1" and v1["tags"] == ["staging"]
    v2 = prompts.register(store, "support", "Be concise: {{question}} -> {{value}}", tags=["production"])
    assert v2["id"] == "v2" and v2["tags"] == ["production"]
    assert prompts.resolve(store, "support")["id"] == "v2"
    assert prompts.resolve(store, "support", tag="staging")["id"] == "v1"
    assert prompts.resolve(store, "support", version="v1")["id"] == "v1"
    # Moving a tag updates both the tag map and version tag lists.
    moved = prompts.tag(store, "support", "v1", "production")
    assert moved["version"] == "v1"
    resolved = prompts.resolve(store, "support", tag="production")
    assert resolved["id"] == "v1"
    listing = prompts.list_prompts(store, "support")["prompts"]["support"]
    assert listing["tags"] == {"staging": "v1", "production": "v1"}
    assert listing["latest"] == "v2"
    assert next(v for v in listing["versions"] if v["id"] == "v2")["tags"] == []
    assert prompts.render("Hi {{name}} {{json}}", {"name": "Ada", "json": {"a": 1}}) == 'Hi Ada {"a": 1}'
    with pytest.raises(ValueError, match="missing prompt variable"):
        prompts.render("Hi {{missing}}", {})
    assert prompts.render("Hi {{missing}}", {}, strict=False) == "Hi {{missing}}"
    with pytest.raises(ValueError):
        prompts.register(store, "../bad", "x")
    with pytest.raises(ValueError):
        prompts.register(store, "support", "")
    with pytest.raises(ValueError):
        prompts.resolve(store, "missing")


def test_prompts_cli_save_list_show_tag_and_play(tmp_path):
    store = tmp_path / "prompts.json"
    db = tmp_path / "runs.db"
    dataset = tmp_path / "cases.json"
    asyncio.run(_record(db))
    jl.evals.save_dataset(dataset, [{"id": "c1", "run_id": "prompt-run", "expect": {"status": "completed"}}])

    def cli(*args):
        return subprocess.run(
            [sys.executable, "-m", "jackline.cli", "--journal", str(db), "--json", *args],
            capture_output=True,
            text=True,
            cwd=tmp_path,
        )

    out = cli("prompts", "--store", str(store), "save", "support", "--template", "Q={{value}}", "--tag", "staging")
    assert out.returncode == 0, out.stderr
    saved = json.loads(out.stdout)
    assert saved["id"] == "v1"
    out = cli("prompts", "--store", str(store), "save", "support", "--template", "Q: {{value}}", "--tag", "production")
    assert out.returncode == 0 and json.loads(out.stdout)["id"] == "v2"
    listed = json.loads(cli("prompts", "--store", str(store), "list").stdout)
    assert listed["prompts"]["support"]["latest"] == "v2"
    shown = json.loads(cli("prompts", "--store", str(store), "show", "support", "--tag", "production").stdout)
    assert shown["template"] == "Q: {{value}}"
    tagged = json.loads(cli("prompts", "--store", str(store), "tag", "support", "v1", "production").stdout)
    assert tagged["version"] == "v1"
    assert (
        json.loads(cli("prompts", "--store", str(store), "show", "support", "--tag", "production").stdout)["id"] == "v1"
    )
    with pytest.raises(ValueError, match="unknown version"):
        prompts.tag(store, "support", "v99", "production")


def test_prompt_playground_over_dataset_with_mock_models(tmp_path):
    db = tmp_path / "runs.db"
    dataset = tmp_path / "cases.json"
    asyncio.run(_record(db))
    jl.evals.save_dataset(dataset, [{"id": "c1", "run_id": "prompt-run", "expect": {"status": "completed"}}])
    store = tmp_path / "prompts.json"
    prompts.register(store, "support", "Answer using {{value}}", tags=["production"])
    resolved = prompts.resolve(store, "support")
    model_a = jl.mock.model(["answer A"], name="a")
    model_b = jl.mock.model(["answer B"], name="b")
    report = prompts.compare_prompts(
        [resolved],
        {"model-a": model_a, "model-b": model_b},
        dataset,
        journal=db,
        budget_usd=0.01,
    )
    assert report["type"] == "jackline-prompt-playground/1"
    assert report["dataset"]["name"] == "cases"
    block = report["prompts"]["support@v1"]
    case = block["cases"][0]
    assert case["case"] == "c1"
    assert case["rendered"] == "Answer using result:hello"
    assert case["outputs"]["model-a"]["output"] == "answer A"
    assert case["outputs"]["model-b"]["output"] == "answer B"
    assert case["outputs"]["model-a"]["spent"]["usd"] >= 0
    # Missing variable is reported per case rather than silently rendering.
    bad = prompts.compare_prompts(
        [{"name": "bad", "version": "v1", "template": "Hi {{missing}}"}],
        {"m": model_a},
        dataset,
        journal=db,
    )
    assert "missing prompt variable" in bad["prompts"]["bad@v1"]["cases"][0]["error"]
