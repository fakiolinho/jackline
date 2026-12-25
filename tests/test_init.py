"""`jackline init`: project scaffolding for gateway config, env example and DevTools."""

from __future__ import annotations

import json
import subprocess
import sys
import tomllib
from pathlib import Path

import pytest

from jackline import init


def test_scaffold_writes_config_env_example_and_devtools_page(tmp_path):
    project = tmp_path / "support-agent"
    result = init.scaffold(project, framework="langgraph")
    assert result["framework"] == "langgraph"
    assert result["scope"] == "agents/support-agent"
    assert [Path(p).name for p in result["files"]] == ["jackline.toml", ".env.example", "devtools.html"]
    assert "ChatOpenAI" in result["snippet"] and "GATEWAY_KEY" in result["snippet"]
    config = tomllib.loads((project / "jackline.toml").read_text())
    assert config["listen"] == "127.0.0.1:8080"
    assert config["journal"] == "runs.db"
    assert config["default_policy"] == "support"
    assert config["auth"]["keys"] == [{"env": "GATEWAY_KEY", "scope": "agents/support-agent"}]
    assert config["policy"]["support"]["allow_tools"] == ["search_documents", "refund_order"]
    assert config["policy"]["support"]["tool"]["search_documents"]["output_label"] == "untrusted"
    assert config["policy"]["support"]["tool"]["refund_order"]["requires_trusted"] is True
    assert config["prices"]["gpt-5.4-mini"]["input"] == 0.75
    env = (project / ".env.example").read_text()
    assert "OPENAI_API_KEY=" in env and "GATEWAY_KEY=gw-local-demo" in env
    html = (project / "devtools.html").read_text()
    assert "/embed.js" in html and "<jackline-devtools-drawer" in html

    # Existing files are refused unless force=True; custom scope is used.
    with pytest.raises(ValueError, match="already exist"):
        init.scaffold(project)
    forced = init.scaffold(project, framework="strands", scope="agents/custom", force=True)
    assert forced["scope"] == "agents/custom"
    assert "OpenAIModel" in forced["snippet"]
    assert 'scope = "agents/custom"' in (project / "jackline.toml").read_text()

    with pytest.raises(ValueError, match="unknown framework"):
        init.scaffold(tmp_path / "bad", framework="unknown-framework")
    with pytest.raises(ValueError, match="scope must not be empty"):
        init.scaffold(tmp_path / "badscope", scope="   ")
    with pytest.raises(ValueError, match="scope must be a printable"):
        init.scaffold(tmp_path / "badscope", scope='agents/"quoted"')
    with pytest.raises(ValueError, match="scope must be a printable"):
        init.scaffold(tmp_path / "badscope", scope="/absolute")


def test_init_cli_text_json_and_force(tmp_path):
    project = tmp_path / "my-agent"
    res = subprocess.run(
        [sys.executable, "-m", "jackline.cli", "init", str(project), "--framework", "vercel-ai"],
        capture_output=True,
        text=True,
    )
    assert res.returncode == 0, res.stdout + res.stderr
    assert "Created jackline.toml, .env.example, devtools.html" in res.stdout
    assert "Scope: agents/my-agent" in res.stdout
    assert "createOpenAI" in res.stdout
    assert "jackline dev --config jackline.toml" in res.stdout

    res = subprocess.run(
        [sys.executable, "-m", "jackline.cli", "--json", "init", str(project), "--framework", "strands"],
        capture_output=True,
        text=True,
    )
    assert res.returncode == 2 and "--force" in res.stderr
    res = subprocess.run(
        [
            sys.executable,
            "-m",
            "jackline.cli",
            "--json",
            "init",
            str(project),
            "--framework",
            "strands",
            "--force",
        ],
        capture_output=True,
        text=True,
    )
    assert res.returncode == 0, res.stdout + res.stderr
    out = json.loads(res.stdout)
    assert out["framework"] == "strands"
    assert out["scope"] == "agents/my-agent"
    assert "OpenAIModel" in out["snippet"]
    assert len(out["files"]) == 3

    res = subprocess.run(
        [sys.executable, "-m", "jackline.cli", "init", str(project), "--framework", "bogus", "--force"],
        capture_output=True,
        text=True,
    )
    assert res.returncode == 2 and "unknown framework" in res.stderr
