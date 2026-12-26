"""Hardened coding-agent sandbox generator and compose wrapper."""

from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

import pytest

import jackline as jl


def _cli(*args: str, cwd: Path) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, "-m", "jackline.cli", *args], capture_output=True, text=True, cwd=cwd)


def test_sandbox_init_generates_hardened_files_and_refuses_dangerous_mounts(tmp_path):
    repo = tmp_path / "repo"
    repo.mkdir()
    target = tmp_path / "sandbox"
    info = jl.sandbox.init(
        target,
        repo=repo,
        scope="agents/task:42",
        allow_hosts=["pypi.org", "github.com"],
        cpus=1.5,
        memory="1g",
        pids_limit=128,
    )
    compose = Path(info["compose"]).read_text()
    gateway = Path(info["gateway_config"]).read_text()
    assert info["repo"] == str(repo.resolve())
    assert info["workspace"] == "/workspace"
    # Agent network is internal; only the gateway is dual-homed.
    assert "internal: true" in compose and "networks: [sandbox, outside]" in compose
    # Hardening defaults.
    assert compose.count("read_only: true") == 2
    assert compose.count('cap_drop: ["ALL"]') == 2
    assert compose.count('security_opt: ["no-new-privileges:true"]') == 2
    assert "pids_limit: 128" in compose and "mem_limit: 1g" in compose and "cpus: 1.5" in compose
    assert "/tmp:rw,noexec,nosuid,size=256m" in compose
    assert f'"{repo.resolve().as_posix()}:/workspace:rw"' in compose
    assert "/var/run/docker.sock" not in compose
    assert str(Path.home()) not in compose
    assert "agents%2Ftask%3A42" in compose
    assert "JACKLINE_GATEWAY_KEY:?" in compose
    # Gateway config keeps the policy and egress allow-list.
    assert "[policy.coding]" in gateway and '"pypi.org"' in gateway and '"github.com"' in gateway
    assert 'scope = "agents/task:42"' in gateway
    assert 'approve = ["network"]' in gateway

    # Existing files need --force, and force overwrites.
    with pytest.raises(FileExistsError):
        jl.sandbox.init(target, repo=repo)
    info2 = jl.sandbox.init(target, repo=repo, force=True, scope="agents/other:1")
    assert "agents/other:1" in Path(info2["gateway_config"]).read_text()

    # Refuse the root, home directory and any ancestor of home.
    with pytest.raises(ValueError):
        jl.sandbox.init(tmp_path / "bad", repo=Path.home())
    with pytest.raises(ValueError):
        jl.sandbox.init(tmp_path / "bad", repo=Path("/"))
    with pytest.raises(ValueError):
        jl.sandbox.init(tmp_path / "bad", repo=Path.home().parent)
    with pytest.raises(ValueError):
        jl.sandbox.init(tmp_path / "bad", repo=tmp_path / "missing")
    with pytest.raises(ValueError):
        jl.sandbox.init(tmp_path / "bad", repo=repo, workspace="relative")


def test_sandbox_default_workspace_and_cli_init(tmp_path):
    out = _cli(
        "--json",
        "sandbox",
        "init",
        str(tmp_path / "sb"),
        "--scope",
        "agents/cli:1",
        "--allow-host",
        "example.com",
        "--allow-host",
        "*.example.org",
        cwd=tmp_path,
    )
    assert out.returncode == 0, out.stdout + out.stderr
    info = json.loads(out.stdout)
    assert Path(info["compose"]).is_file() and Path(info["gateway_config"]).is_file()
    assert Path(info["repo"]).is_dir() and Path(info["repo"]).name == "workspace"
    assert "example.com" in Path(info["gateway_config"]).read_text()
    assert "*.example.org" in Path(info["gateway_config"]).read_text()
    assert info["next"].startswith("export JACKLINE_GATEWAY_KEY=")
    # Refusal surfaces as a CLI usage error (exit 2), not a traceback.
    bad = _cli("sandbox", "init", str(tmp_path / "bad"), "--repo", str(Path.home()), cwd=tmp_path)
    assert bad.returncode == 2 and "refusing to mount" in bad.stderr


def test_sandbox_up_down_build_compose_commands(tmp_path, monkeypatch):
    from jackline import sandbox

    target = tmp_path / "sb"
    sandbox.init(target, cpus=1, pids_limit=64)
    calls: list[tuple[list[str], dict[str, str] | None, Path | None]] = []

    def fake_run(cmd, *, cwd=None, env=None, text=None, capture_output=None, check=None):
        calls.append((list(cmd), env, cwd))
        return subprocess.CompletedProcess(cmd, 0, "", "")

    monkeypatch.setattr(sandbox.subprocess, "run", fake_run)
    sandbox.up(target, docker="docker --context orbstack", env={"JACKLINE_GATEWAY_KEY": "k"}, capture_output=True)
    sandbox.up(target, detach=False, docker="docker", env={"JACKLINE_GATEWAY_KEY": "k"})
    sandbox.down(target, docker="docker", volumes=True)
    compose = str((target / "compose.yaml").resolve())
    assert calls[0][0] == ["docker", "--context", "orbstack", "compose", "-f", compose, "up", "-d"]
    assert calls[0][1] is not None and calls[0][1]["JACKLINE_GATEWAY_KEY"] == "k"
    assert calls[0][2] == target.resolve()
    assert calls[1][0] == ["docker", "compose", "-f", compose, "up"]
    assert calls[2][0] == ["docker", "compose", "-f", compose, "down", "-v"]

    monkeypatch.setattr(
        sandbox.subprocess,
        "run",
        lambda *a, **k: subprocess.CompletedProcess(a[0], 1, "", "boom"),
    )
    with pytest.raises(RuntimeError):
        sandbox.up(target, env={"JACKLINE_GATEWAY_KEY": "k"})
    with pytest.raises(FileNotFoundError):
        sandbox.up(tmp_path / "missing")


def test_sandbox_rejects_config_and_command_injection(tmp_path):
    import tomllib

    from jackline import sandbox

    repo = tmp_path / "repo"
    repo.mkdir()
    base = tmp_path / "base"
    sandbox.init(base, repo=repo, scope="agents/task:1", allow_hosts=["example.com"], memory="1g")
    config = tomllib.loads((base / "jackline.toml").read_text())
    assert config["budget"][0]["scope"] == "agents/task:1"
    assert config["policy"]["coding"]["allow_hosts"] == ["example.com"]

    bad_cases = [
        {"workspace": "/work space"},
        {"workspace": '/work"\nmalicious: true'},
        {"workspace": "/work/../etc"},
        {"scope": 'agents/x", allow_hosts = ["*"]'},
        {"scope": "agents/x\nmalicious = true"},
        {"allow_hosts": ['x", "*']},
        {"allow_hosts": ["bad host"]},
        {"allow_hosts": ['example.com\nmode = "shadow']},
        {"memory": "2g\n    privileged: true"},
        {"agent_image": 'image"\n    privileged: true'},
        {"gateway_image": "bad image"},
        {"cpus": float("nan")},
        {"cpus": 0},
        {"pids_limit": 0},
    ]
    for index, kwargs in enumerate(bad_cases):
        with pytest.raises(ValueError):
            sandbox.init(tmp_path / f"bad-{index}", repo=repo, **kwargs)
        assert not (tmp_path / f"bad-{index}").exists()
