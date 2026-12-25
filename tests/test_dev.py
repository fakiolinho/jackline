"""`jackline dev`: config parsing and gateway + DevTools orchestration."""

from __future__ import annotations

import socket
from pathlib import Path

import pytest

import jackline.devtools as devtools
from jackline import dev


def _free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def test_read_dev_config_resolves_journal_listen_and_admin_env(tmp_path):
    config = tmp_path / "jackline.toml"
    config.write_text(
        'listen = "127.0.0.1:18999"\n'
        'journal = "state/runs.db"\n'
        'mode = "enforce"\n'
        "[upstream]\n"
        'base_url = "https://api.openai.com/v1"\n'
        "[admin]\n"
        'key_env = "MY_ADMIN_KEY"\n'
    )
    settings = dev.read_dev_config(config)
    assert settings["journal"] == str((tmp_path / "state" / "runs.db").resolve())
    assert settings["host"] == "127.0.0.1" and settings["port"] == 18999
    assert settings["admin_key_env"] == "MY_ADMIN_KEY"
    assert settings["has_otel"] is False
    assert dev.gateway_base_url(settings) == "http://127.0.0.1:18999"
    assert dev.read_dev_config(config)["listen"] == "127.0.0.1:18999"

    ipv6 = tmp_path / "v6.toml"
    ipv6.write_text('listen = "[::1]:18080"\njournal = "/tmp/r.db"\n[otel]\nformat = "json"\n')
    parsed = dev.read_dev_config(ipv6)
    assert parsed["host"] == "::1" and parsed["port"] == 18080
    assert dev.gateway_base_url(parsed) == "http://[::1]:18080"
    assert parsed["has_otel"] is True

    for bad in ['listen = "127.0.0.1"\n', 'listen = "127.0.0.1:notaport"\n', 'listen = "127.0.0.1:99999"\n']:
        bad_path = tmp_path / "bad.toml"
        bad_path.write_text(bad + 'journal = "runs.db"\n')
        with pytest.raises(ValueError):
            dev.read_dev_config(bad_path)
    with pytest.raises(ValueError):
        dev.read_dev_config(tmp_path / "missing.toml")


def test_find_gateway_binary_explicit_env_and_path(monkeypatch, tmp_path):
    assert dev.find_gateway_binary("/opt/jackline-gateway") == "/opt/jackline-gateway"
    monkeypatch.setenv("JACKLINE_GATEWAY", "/env/jackline-gateway")
    assert dev.find_gateway_binary() == "/env/jackline-gateway"
    monkeypatch.delenv("JACKLINE_GATEWAY")
    monkeypatch.setattr(
        dev.shutil, "which", lambda name: "/path/jackline-gateway" if name == "jackline-gateway" else None
    )
    assert dev.find_gateway_binary() == "/path/jackline-gateway"
    monkeypatch.setattr(dev.shutil, "which", lambda name: None)
    monkeypatch.setattr(dev, "__file__", str(tmp_path / "repo" / "python" / "jackline" / "dev.py"))
    assert dev.find_gateway_binary() is None


def test_run_dev_starts_devtools_embed_and_gateway(monkeypatch, tmp_path, capsys):
    registry = tmp_path / "devtools.json"
    monkeypatch.setenv("JACKLINE_DEVTOOLS_REGISTRY", str(registry))
    gateway_port = _free_port()
    ui_port = _free_port()
    config = tmp_path / "jackline.toml"
    config.write_text(
        f'listen = "127.0.0.1:{gateway_port}"\n'
        f'journal = "{(tmp_path / "runs.db").resolve().as_posix()}"\n'
        'mode = "enforce"\n'
        "[upstream]\n"
        'base_url = "https://api.openai.com/v1"\n'
    )

    class FakeProc:
        def __init__(self, args, env=None):
            self.args = list(args)
            self.returncode = 0

        def poll(self):
            return self.returncode

        def terminate(self):
            pass

        def wait(self, timeout=None):
            return 0

        def kill(self):
            pass

    spawned: list[list[str]] = []
    spawned_configs: list[tuple[str, str]] = []

    def fake_popen(args, env=None):
        spawned.append(list(args))
        cfg_path = Path(args[-1])
        spawned_configs.append((str(cfg_path), cfg_path.read_text(encoding="utf-8")))
        return FakeProc(args, env=env)

    monkeypatch.setattr(dev.subprocess, "Popen", fake_popen)
    checks = {"count": 0}

    def fake_healthy(url, timeout=0.4):
        checks["count"] += 1
        return checks["count"] > 1  # first check: not running; then spawn and become healthy

    monkeypatch.setattr(dev, "_healthy", fake_healthy)
    code = dev.run_dev(
        config,
        gateway_bin="/fake/jackline-gateway",
        ui_port=ui_port,
        project="dev-test",
        wait_seconds=1,
    )
    assert code == 0
    assert len(spawned) == 1 and spawned[0][:3] == ["/fake/jackline-gateway", "serve", "--config"]
    temp_config_path, temp_config_text = spawned_configs[0]
    assert temp_config_path != str(config.resolve())
    assert "[otel]" in temp_config_text
    assert f'endpoint = "http://127.0.0.1:{ui_port}"' in temp_config_text
    assert 'format = "json"' in temp_config_text
    assert not Path(temp_config_path).exists(), "temporary dev config should be cleaned up"
    output = capsys.readouterr().out
    assert f"Jackline devtools: http://127.0.0.1:{ui_port}/" in output
    assert f"Jackline gateway: http://127.0.0.1:{gateway_port}" in output
    assert f'<jackline-devtools-drawer port="{ui_port}"' in output
    assert "/embed.js" in output
    assert "Gateway traces: enabled for this dev run with a temporary [otel] config." in output
    assert devtools.list_devtools_servers() == []


def test_run_dev_no_ui_and_reuse_running_gateway(monkeypatch, tmp_path, capsys):
    gateway_port = _free_port()
    config = tmp_path / "jackline.toml"
    config.write_text(f'listen = "127.0.0.1:{gateway_port}"\njournal = "runs.db"\n')
    monkeypatch.setattr(dev, "_healthy", lambda url, timeout=0.4: True)

    def fail_popen(*args, **kwargs):
        raise AssertionError("should not spawn gateway when one is already healthy")

    monkeypatch.setattr(dev.subprocess, "Popen", fail_popen)

    # The gateway is reused, so break the wait loop via the SIGTERM stop hook path.
    def stop_loop(_seconds):
        raise KeyboardInterrupt

    monkeypatch.setattr(dev.time, "sleep", stop_loop)
    assert dev.run_dev(config, no_ui=True, wait_seconds=1) == 130
    output = capsys.readouterr().out
    assert "Using the running gateway at that URL." in output
    assert "Jackline devtools:" not in output


def test_run_dev_uses_original_config_when_otel_is_already_configured(monkeypatch, tmp_path, capsys):
    registry = tmp_path / "devtools.json"
    monkeypatch.setenv("JACKLINE_DEVTOOLS_REGISTRY", str(registry))
    gateway_port = _free_port()
    ui_port = _free_port()
    config = tmp_path / "jackline.toml"
    config.write_text(
        f'listen = "127.0.0.1:{gateway_port}"\njournal = "runs.db"\n'
        '[otel]\nendpoint = "http://127.0.0.1:9999"\nformat = "json"\nlogs = false\n'
    )

    class FakeProc:
        returncode = 0

        def poll(self):
            return 0

        def terminate(self):
            pass

        def wait(self, timeout=None):
            return 0

        def kill(self):
            pass

    spawned: list[str] = []
    monkeypatch.setattr(dev.subprocess, "Popen", lambda args, env=None: (spawned.append(args[-1]), FakeProc())[1])
    checks = {"n": 0}

    def healthy(url, timeout=0.4):
        checks["n"] += 1
        return checks["n"] > 1

    monkeypatch.setattr(dev, "_healthy", healthy)
    assert dev.run_dev(config, gateway_bin="/fake/gateway", ui_port=ui_port, project="otel-test") == 0
    assert spawned == [str(config.resolve())]
    assert "using the configured [otel] section" in capsys.readouterr().out
