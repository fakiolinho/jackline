"""One-command local development stack: gateway + DevTools.

``jackline dev`` starts (or reuses) the running gateway from ``jackline.toml``
and a loopback DevTools server pointed at the same journal, then prints the
URLs and the embed snippet for the in-app drawer. It is a local convenience
wrapper around ``jackline-gateway serve`` and ``jackline ui``.
"""

from __future__ import annotations

import os
import shutil
import signal
import subprocess
import tempfile
import threading
import time
from pathlib import Path
from typing import Any
from urllib.request import urlopen

try:  # Python 3.11+
    import tomllib
except ModuleNotFoundError:  # pragma: no cover
    tomllib = None  # type: ignore[assignment]

__all__ = ["find_gateway_binary", "read_dev_config", "run_dev"]


def read_dev_config(path: str | Path) -> dict[str, Any]:
    """Read the gateway config fields needed to run the local dev stack."""
    config_path = Path(path)
    try:
        text = config_path.read_text(encoding="utf-8")
    except OSError as exc:
        raise ValueError(f"can't read gateway config `{config_path}`: {exc}") from None
    if tomllib is None:
        raise ValueError("jackline dev needs Python 3.11+ for TOML config reading")
    try:
        raw = tomllib.loads(text)
    except tomllib.TOMLDecodeError as exc:
        raise ValueError(f"invalid gateway config `{config_path}`: {exc}") from None
    journal = Path(str(raw.get("journal") or "jackline.db"))
    if not journal.is_absolute():
        journal = (config_path.resolve().parent / journal).resolve()
    listen = str(raw.get("listen") or "127.0.0.1:8080")
    host, port = parse_listen(listen)
    admin = raw.get("admin") if isinstance(raw.get("admin"), dict) else {}
    admin_key_env = str(admin.get("key_env") or "JACKLINE_ADMIN_KEY")
    return {
        "config": str(config_path.resolve()),
        "raw": text,
        "journal": str(journal),
        "listen": listen,
        "host": host,
        "port": port,
        "admin_key_env": admin_key_env,
        "has_otel": any(line.strip().startswith("[otel]") for line in text.splitlines()),
    }


def parse_listen(value: str) -> tuple[str, int]:
    value = value.strip()
    if not value:
        raise ValueError("listen address is empty")
    if value.startswith("["):
        end = value.find("]")
        if end == -1 or end + 1 >= len(value) or value[end + 1] != ":":
            raise ValueError(f"invalid listen address `{value}`")
        host = value[1:end]
        port_text = value[end + 2 :]
    else:
        if ":" not in value:
            raise ValueError(f"invalid listen address `{value}`")
        host, port_text = value.rsplit(":", 1)
    try:
        port = int(port_text)
    except ValueError:
        raise ValueError(f"invalid listen port in `{value}`") from None
    if not 1 <= port <= 65535:
        raise ValueError(f"listen port must be between 1 and 65535 in `{value}`")
    return host, port


def _url_host(host: str) -> str:
    if host in ("", "0.0.0.0", "::", "[::]"):
        return "127.0.0.1"
    bare = host.strip("[]")
    return f"[{bare}]" if ":" in bare else bare


def gateway_base_url(settings: dict[str, Any]) -> str:
    return f"http://{_url_host(str(settings['host']))}:{settings['port']}"


def find_gateway_binary(explicit: str | None = None) -> str | None:
    if explicit:
        return explicit
    env = os.environ.get("JACKLINE_GATEWAY")
    if env:
        return env
    found = shutil.which("jackline-gateway")
    if found:
        return found
    # Useful when running from a source checkout after `cargo build`.
    repo = Path(__file__).resolve().parents[2]
    for candidate in (repo / "target" / "release" / "jackline-gateway", repo / "target" / "debug" / "jackline-gateway"):
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(candidate)
    return None


def _healthy(url: str, timeout: float = 0.4) -> bool:
    try:
        with urlopen(f"{url}/healthz", timeout=timeout) as resp:
            return resp.status == 200
    except Exception:
        return False


def _wait_healthy(url: str, proc: subprocess.Popen[Any] | None, timeout: float) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if _healthy(url):
            return True
        if proc is not None and proc.poll() is not None:
            return False
        time.sleep(0.1)
    return False


def run_dev(
    config: str | Path = "jackline.toml",
    *,
    gateway_bin: str | None = None,
    ui_port: int | None = None,
    project: str | None = None,
    traces: str | Path | None = None,
    annotations: str | Path | None = None,
    datasets: Any = None,
    evals: Any = None,
    online_evals: Any = None,
    gateway_url: str | None = None,
    admin_key_env: str | None = None,
    no_ui: bool = False,
    wait_seconds: float = 15.0,
) -> int:
    """Run the gateway and local DevTools until interrupted."""
    settings = read_dev_config(config)
    gateway = gateway_url or gateway_base_url(settings)
    journal = settings["journal"]
    traces_path = traces if traces is not None else os.environ.get("JACKLINE_TRACE_FILE")
    if not no_ui and traces_path is None:
        traces_path = str(Path(str(journal) + ".traces.jsonl"))
    admin_env = admin_key_env or str(settings["admin_key_env"])
    server = None
    entry: dict[str, Any] | None = None
    server_thread = None
    temp_config: Path | None = None
    effective_config = Path(settings["config"])
    if not no_ui:
        from . import devtools

        server, entry, reused = devtools.start_devtools_server(
            journal=journal,
            traces=traces_path,
            host="127.0.0.1",
            port=ui_port,
            project=project,
            annotations=annotations,
            evals=evals,
            online_evals=online_evals,
            datasets=datasets,
            gateway_url=gateway,
            admin_key_env=admin_env,
        )
        if server is not None:
            server_thread = threading.Thread(target=server.serve_forever, daemon=True)
            server_thread.start()
        ui_url = str((entry or {}).get("url") or "").rstrip("/")
        if not ui_url:
            ui_url = f"http://127.0.0.1:{ui_port or devtools.DEFAULT_PORT}"
        print(f"Jackline devtools: {ui_url}/  ({'reused existing server' if reused else 'started'})")
        port = int((entry or {}).get("port") or ui_port or devtools.DEFAULT_PORT)
        print("Embed in your app:")
        print(f'  <script src="{ui_url}/embed.js"></script>')
        print(f'  <jackline-devtools-drawer port="{port}" side="right"></jackline-devtools-drawer>')
        if not settings["has_otel"]:
            try:
                fd, temp_name = tempfile.mkstemp(
                    prefix=".jackline-dev-",
                    suffix=".toml",
                    dir=str(Path(settings["config"]).parent),
                )
                with os.fdopen(fd, "w", encoding="utf-8") as handle:
                    handle.write(settings["raw"])
                    if settings["raw"] and not settings["raw"].endswith("\n"):
                        handle.write("\n")
                    handle.write(f'\n[otel]\nendpoint = "{ui_url}"\nformat = "json"\nlogs = false\n')
                temp_config = Path(temp_name)
                effective_config = temp_config
                print("Gateway traces: enabled for this dev run with a temporary [otel] config.")
            except OSError as exc:
                print("To show gateway traces in DevTools, add to jackline.toml:")
                print("[otel]")
                print(f'endpoint = "{ui_url}"')
                print('format = "json"')
                print("logs = false")
                print(f"(couldn't write temporary config: {exc})")
        else:
            print("Gateway traces: using the configured [otel] section.")
    print(f"Jackline gateway: {gateway}")
    print(f"Journal: {journal}")

    proc: subprocess.Popen[Any] | None = None
    stop_requested = False

    def _stop(signum: int, frame: Any) -> None:
        nonlocal stop_requested
        stop_requested = True

    old_term = None
    try:
        old_term = signal.signal(signal.SIGTERM, _stop)
    except (ValueError, OSError):
        old_term = None
    try:
        if _healthy(gateway):
            print("Using the running gateway at that URL.")
        else:
            binary = find_gateway_binary(gateway_bin)
            if binary is None:
                raise ValueError(
                    "jackline-gateway binary not found: install it on PATH, set JACKLINE_GATEWAY, "
                    "pass --gateway-bin, or run from a source checkout with `cargo build -p jackline-gateway`"
                )
            print(f"Starting gateway: {binary} serve --config {effective_config}")
            proc = subprocess.Popen(
                [binary, "serve", "--config", str(effective_config)],
                env=os.environ.copy(),
            )
            if not _wait_healthy(gateway, proc, wait_seconds):
                code = proc.poll()
                if code is None:
                    raise ValueError(f"gateway didn't become healthy at {gateway} within {wait_seconds:g}s")
                raise ValueError(f"gateway exited with code {code} before becoming healthy")
        if no_ui:
            while not stop_requested:
                if proc is not None and proc.poll() is not None:
                    return int(proc.returncode or 0)
                time.sleep(0.2)
        else:
            while not stop_requested:
                if proc is not None and proc.poll() is not None:
                    return int(proc.returncode or 0)
                time.sleep(0.2)
        return 130 if stop_requested else 0
    except KeyboardInterrupt:
        return 130
    finally:
        if proc is not None and proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
        if temp_config is not None:
            try:
                temp_config.unlink(missing_ok=True)
            except OSError:
                pass
        if not no_ui and entry is not None:
            from . import devtools

            if server is not None:
                server.shutdown()
                server.server_close()
                devtools.unregister_devtools_server(entry)
        if old_term is not None:
            try:
                signal.signal(signal.SIGTERM, old_term)
            except (ValueError, OSError):
                pass
