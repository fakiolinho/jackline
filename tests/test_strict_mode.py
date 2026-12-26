"""Best-effort strict mode: direct host sockets are refused or warned, while
sockets inside Jackline-mediated tools and model adapters still work."""

from __future__ import annotations

import socket

import pytest

import jackline as jl


def _listener() -> tuple[socket.socket, int]:
    server = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    server.bind(("127.0.0.1", 0))
    server.listen()
    return server, server.getsockname()[1]


def _closed_port() -> int:
    sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock.bind(("127.0.0.1", 0))
    port = sock.getsockname()[1]
    sock.close()
    return port


def test_strict_refuses_unmediated_socket_connections():
    original = socket.socket.connect
    with pytest.raises(jl.UnmediatedCall, match="unmediated network connection"):
        with jl.strict():
            sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            try:
                sock.connect(("127.0.0.1", 1))
            finally:
                sock.close()
    assert socket.socket.connect is original


def test_strict_warn_mode_warns_but_does_not_replace_the_socket_error():
    port = _closed_port()
    with pytest.warns(jl.UnmediatedCallWarning, match="unmediated network connection"):
        with jl.strict("warn"):
            sock = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
            sock.settimeout(0.2)
            try:
                with pytest.raises(OSError) as info:
                    sock.connect(("127.0.0.1", port))
                assert not isinstance(info.value, jl.UnmediatedCall)
            finally:
                sock.close()


def test_nested_strict_contexts_use_the_strongest_mode_and_restore():
    port = _closed_port()
    original = socket.socket.connect
    with jl.strict("warn"):
        with pytest.raises(jl.UnmediatedCall):
            with jl.strict():
                socket.socket().connect(("127.0.0.1", port))
        # The outer warn context is active again.
        sock = socket.socket()
        sock.settimeout(0.2)
        try:
            with pytest.warns(jl.UnmediatedCallWarning):
                with pytest.raises(OSError):
                    sock.connect(("127.0.0.1", port))
        finally:
            sock.close()
    assert socket.socket.connect is original
    with pytest.raises(ValueError):
        with jl.strict("nope"):  # type: ignore[arg-type]
            pass


async def test_a_tool_inside_strict_mode_can_connect():
    server, port = _listener()
    try:

        @jl.tool(effect="read_only")
        def connect_tool():
            with socket.create_connection(("127.0.0.1", port), timeout=1):
                return "connected"

        async def agent(run: jl.Run):
            handle = await run.call(connect_tool)
            return run.reveal(handle)

        with jl.strict():
            result = await jl.start(agent, journal=jl.journal.memory())
        assert result.status == "completed", result.error
        assert result.value == "connected"
    finally:
        server.close()


async def test_a_model_adapter_inside_strict_mode_can_connect():
    server, port = _listener()
    try:

        class NetModel(jl.Model):
            target = "test:net"
            mocked = False
            price_key = None

            async def execute(self, request):
                with socket.create_connection(("127.0.0.1", port), timeout=1):
                    pass
                return {"text": "ok", "stop_reason": "end_turn", "model": "test", "usage": {}}

        async def agent(run: jl.Run):
            reply = await run.llm(NetModel(), [jl.user("hi")])
            return run.reveal(reply)["text"]

        with jl.strict():
            result = await jl.start(agent, journal=jl.journal.memory())
        assert result.status == "completed", result.error
        assert result.value == "ok"
    finally:
        server.close()


async def test_late_sync_tool_work_loses_mediation_after_a_deadline():
    import threading
    import time

    captured: list[BaseException] = []
    finished = threading.Event()

    @jl.tool(effect="read_only")
    def late_network():
        time.sleep(0.1)
        try:
            socket.create_connection(("127.0.0.1", 1), timeout=0.2)
        except BaseException as exc:
            captured.append(exc)
        finally:
            finished.set()
        return "late"

    async def agent(run: jl.Run):
        try:
            await run.call(late_network)
        except jl.DeadlineExceeded:
            return "stopped"

    with jl.strict():
        result = await jl.start(agent, budget=jl.Budget(seconds=0.03), journal=jl.journal.memory())
        assert result.value == "stopped", result.error
        assert finished.wait(timeout=2)
    assert captured and isinstance(captured[0], jl.UnmediatedCall), captured


def test_strict_refuses_unmediated_subprocesses():
    import os
    import subprocess
    import sys

    with pytest.raises(jl.UnmediatedCall, match="unmediated subprocess"):
        with jl.strict():
            subprocess.run([sys.executable, "-c", "pass"], check=True)
    with pytest.raises(jl.UnmediatedCall, match="unmediated subprocess"):
        with jl.strict():
            os.system("exit 0")


async def test_a_tool_inside_strict_mode_can_spawn_a_subprocess():
    import subprocess
    import sys

    @jl.tool(effect="read_only")
    def run_tool():
        return subprocess.run([sys.executable, "-c", "print('ok')"], capture_output=True, text=True, check=True).stdout

    async def agent(run: jl.Run):
        return run.reveal(await run.call(run_tool))

    with jl.strict():
        result = await jl.start(agent, journal=jl.journal.memory())
    assert result.status == "completed", result.error
    assert result.value.strip() == "ok"


def test_strict_refuses_unmediated_udp_sendto():
    with pytest.raises(jl.UnmediatedCall, match="unmediated network connection"):
        with jl.strict():
            sock = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            try:
                sock.sendto(b"x", ("127.0.0.1", 9))
            finally:
                sock.close()


async def test_a_tool_inside_strict_mode_can_send_udp():
    receiver = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    receiver.bind(("127.0.0.1", 0))
    port = receiver.getsockname()[1]
    try:

        @jl.tool(effect="read_only")
        def udp_tool():
            sender = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
            try:
                sender.sendto(b"ping", ("127.0.0.1", port))
            finally:
                sender.close()
            return receiver.recvfrom(16)[0].decode()

        async def agent(run: jl.Run):
            return run.reveal(await run.call(udp_tool))

        with jl.strict():
            result = await jl.start(agent, journal=jl.journal.memory())
        assert result.status == "completed", result.error
        assert result.value == "ping"
    finally:
        receiver.close()


async def test_strict_refuses_urllib_on_the_host_and_allows_a_tool():
    import http.server
    import threading
    import urllib.request

    class Handler(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            body = b"ok"
            self.send_response(200)
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *args):
            pass

    server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    url = f"http://127.0.0.1:{server.server_address[1]}/"
    try:
        with pytest.raises(jl.UnmediatedCall, match="unmediated "):
            with jl.strict():
                urllib.request.urlopen(url)

        @jl.tool(effect="read_only")
        def fetch_tool():
            with urllib.request.urlopen(url) as response:
                return response.read().decode()

        async def agent(run: jl.Run):
            return run.reveal(await run.call(fetch_tool))

        with jl.strict():
            result = await jl.start(agent, journal=jl.journal.memory())
        assert result.status == "completed", result.error
        assert result.value == "ok"
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def test_strict_refuses_unmediated_dns_lookups():
    with pytest.raises(jl.UnmediatedCall, match="unmediated DNS lookup"):
        with jl.strict():
            socket.getaddrinfo("localhost", 80)
    with pytest.raises(jl.UnmediatedCall, match="unmediated DNS lookup"):
        with jl.strict():
            socket.gethostbyname("localhost")


async def test_async_mediated_tool_can_resolve_and_connect_under_strict_mode():
    import asyncio

    async def handler(reader: asyncio.StreamReader, writer: asyncio.StreamWriter):
        writer.write(b"ok")
        await writer.drain()
        writer.close()

    server = await asyncio.start_server(handler, "127.0.0.1", 0)
    port = server.sockets[0].getsockname()[1]
    try:

        @jl.tool(effect="read_only")
        async def async_tool():
            reader, writer = await asyncio.open_connection("localhost", port)
            data = await reader.readexactly(2)
            writer.close()
            await writer.wait_closed()
            return data.decode()

        async def agent(run: jl.Run):
            return run.reveal(await run.call(async_tool))

        with jl.strict():
            result = await jl.start(agent, journal=jl.journal.memory())
        assert result.status == "completed", result.error
        assert result.value == "ok"

        # Host async connections are refused, including their DNS lookup.
        with pytest.raises(jl.UnmediatedCall):
            with jl.strict():
                await asyncio.open_connection("localhost", port)
    finally:
        server.close()
        await server.wait_closed()


async def test_strict_refuses_os_exec_and_allows_os_spawn_in_a_tool():
    import os
    import sys

    if hasattr(os, "fork"):
        with pytest.raises(jl.UnmediatedCall, match="unmediated subprocess"):
            with jl.strict():
                os.fork()
    if hasattr(os, "spawnv"):
        with pytest.raises(jl.UnmediatedCall, match="unmediated subprocess"):
            with jl.strict():
                os.spawnv(os.P_WAIT, sys.executable, [sys.executable, "-c", "pass"])

        @jl.tool(effect="read_only")
        def spawn_tool():
            return os.spawnv(os.P_WAIT, sys.executable, [sys.executable, "-c", "pass"])

        async def agent(run: jl.Run):
            return run.reveal(await run.call(spawn_tool))

        with jl.strict():
            result = await jl.start(agent, journal=jl.journal.memory())
        assert result.status == "completed", result.error
        assert result.value == 0


def test_strict_refuses_multiprocessing_spawn_and_restores_launchers():
    import multiprocessing

    with pytest.raises(jl.UnmediatedCall, match="unmediated subprocess"):
        with jl.strict():
            proc = multiprocessing.get_context("spawn").Process(target=len, args=([],))
            try:
                proc.start()
            finally:
                proc.close()

    # The launcher is restored once strict mode exits.
    try:
        import _posixsubprocess
    except ImportError:
        return
    original = _posixsubprocess.fork_exec
    with jl.strict():
        assert _posixsubprocess.fork_exec is not original
    assert _posixsubprocess.fork_exec is original


def test_strict_refuses_posix_module_process_aliases():
    try:
        import posix
    except ImportError:
        pytest.skip("no posix module on this platform")

    # Replace fork/forkpty with harmless sentinels: if the guard fails the
    # test records a call instead of forking the pytest process.
    original_fork = posix.fork
    calls: list[str] = []

    def fake_fork() -> int:
        calls.append("fork")
        return 0

    posix.fork = fake_fork
    try:
        with pytest.raises(jl.UnmediatedCall, match="unmediated subprocess"):
            with jl.strict():
                posix.fork()
        assert calls == []
        assert posix.fork is fake_fork
    finally:
        posix.fork = original_fork

    with pytest.raises(jl.UnmediatedCall, match="unmediated subprocess"):
        with jl.strict():
            posix.system("exit 0")

    if hasattr(posix, "forkpty"):
        original_forkpty = posix.forkpty

        def fake_forkpty() -> tuple[int, int]:
            calls.append("forkpty")
            return (-1, -1)

        posix.forkpty = fake_forkpty
        try:
            with pytest.raises(jl.UnmediatedCall, match="unmediated subprocess"):
                with jl.strict():
                    posix.forkpty()
            assert calls == []
            assert posix.forkpty is fake_forkpty
        finally:
            posix.forkpty = original_forkpty


async def test_a_detached_task_does_not_stay_mediated_after_the_effect_ends():
    import asyncio
    import socket

    gate = asyncio.Event()
    done = asyncio.Event()
    tasks: list[asyncio.Task[None]] = []
    caught: dict[str, BaseException] = {}

    async def detached():
        await gate.wait()
        try:
            socket.getaddrinfo("localhost", 80)
        except BaseException as exc:
            caught["error"] = exc
        finally:
            done.set()

    @jl.tool(effect="read_only")
    async def probe():
        tasks.append(asyncio.create_task(detached()))
        return "ok"

    async def agent(run: jl.Run):
        return run.reveal(await run.call(probe))

    with jl.strict():
        result = await jl.start(agent, journal=jl.journal.memory())
        assert result.status == "completed", result.error
        gate.set()
        await done.wait()
        await asyncio.gather(*tasks)
    assert isinstance(caught.get("error"), jl.UnmediatedCall), caught
