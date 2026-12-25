"""Best-effort runtime guard against unmediated network and subprocess calls.

``jl.strict()`` patches ``socket.socket.connect``/``connect_ex``/``sendto``/
``sendmsg``, name resolution (``getaddrinfo``/``gethostbyname*``/
``gethostbyaddr``), ``subprocess.Popen``, the ``os``/``posix`` process
primitives (``system``, ``popen``, ``fork``, ``forkpty``, ``spawn*``,
``exec*``, ``posix_spawn*``, ``startfile``) and the low-level process
launchers used by ``multiprocessing`` (``_posixsubprocess.fork_exec`` on
POSIX, ``_winapi.CreateProcess`` on Windows) while it is active.
Network connections, DNS lookups and subprocess launches during a
Jackline-mediated effect (a tool, model adapter, approver or reconciler) are
allowed; ones made by host code outside one are refused or warned about. It
is best-effort: native extensions, already-open sockets/handles, threads that
don't inherit the context and non-Python code are not intercepted. Use a
sandbox for hard isolation.
"""

from __future__ import annotations

import asyncio
import contextlib
import contextvars
import os
import socket
import subprocess
import threading
import warnings
from collections.abc import Iterator
from typing import Literal

from .errors import UnmediatedCall, UnmediatedCallWarning

__all__ = ["UnmediatedCall", "UnmediatedCallWarning", "strict"]


class _EffectState:
    """Mutable activity flag shared by tasks that inherit this context.

    A plain ContextVar[bool] is copied into child tasks; a detached task
    spawned during an effect would keep seeing ``True`` after the effect ends.
    Sharing a mutable state object lets the effect deactivate every inherited
    context when it exits.
    """

    __slots__ = ("active",)

    def __init__(self) -> None:
        self.active = True


_MEDIATED: contextvars.ContextVar[_EffectState | None] = contextvars.ContextVar(
    "jackline_mediated_effect", default=None
)

_lock = threading.RLock()
_depth = 0
_refuse = 0
_warn = 0
_installed = False
_orig_connect = None
_orig_connect_ex = None
_orig_sendto = None
_orig_sendmsg = None
_orig_getaddrinfo = None
_orig_gethostbyname = None
_orig_gethostbyname_ex = None
_orig_gethostbyaddr = None
_orig_run_in_executor = None
_orig_popen_init = None
_orig_os_system = None
_orig_os_procs: dict[str, object] = {}
_orig_posix_procs: list[tuple[object, str, object]] = []
_orig_fork_exec = None
_orig_create_process = None


@contextlib.contextmanager
def mediated_effect() -> Iterator[None]:
    """Internal: mark the current async context as inside a mediated effect."""
    state = _EffectState()
    token = _MEDIATED.set(state)
    try:
        yield
    finally:
        state.active = False
        _MEDIATED.reset(token)


def _check(what: str) -> None:
    state = _MEDIATED.get()
    if state is not None and state.active:
        return
    with _lock:
        refuse = _refuse > 0
    message = f"unmediated {what} outside a Jackline-mediated effect; call it through a Jackline tool or model adapter"
    if refuse:
        raise UnmediatedCall(message)
    warnings.warn(message, UnmediatedCallWarning, stacklevel=4)


def _install() -> None:
    global _installed, _orig_connect, _orig_connect_ex, _orig_sendto, _orig_sendmsg
    global _orig_getaddrinfo, _orig_gethostbyname, _orig_gethostbyname_ex, _orig_gethostbyaddr
    global _orig_run_in_executor, _orig_popen_init, _orig_os_system, _orig_os_procs, _orig_posix_procs
    global _orig_fork_exec, _orig_create_process
    if _installed:
        return
    _orig_connect = socket.socket.connect
    _orig_connect_ex = socket.socket.connect_ex
    _orig_sendto = getattr(socket.socket, "sendto", None)
    _orig_sendmsg = getattr(socket.socket, "sendmsg", None)
    _orig_getaddrinfo = socket.getaddrinfo
    _orig_gethostbyname = socket.gethostbyname
    _orig_gethostbyname_ex = socket.gethostbyname_ex
    _orig_gethostbyaddr = socket.gethostbyaddr
    _orig_run_in_executor = asyncio.BaseEventLoop.run_in_executor
    _orig_popen_init = subprocess.Popen.__init__
    _orig_os_system = os.system

    def connect(self: socket.socket, address: object) -> None:
        if getattr(self, "family", None) in (socket.AF_INET, socket.AF_INET6):
            _check("network connection")
        assert _orig_connect is not None
        return _orig_connect(self, address)

    def connect_ex(self: socket.socket, address: object) -> int:
        if getattr(self, "family", None) in (socket.AF_INET, socket.AF_INET6):
            _check("network connection")
        assert _orig_connect_ex is not None
        return _orig_connect_ex(self, address)

    def sendto(self: socket.socket, data: bytes, *args: object) -> int:
        if getattr(self, "family", None) in (socket.AF_INET, socket.AF_INET6):
            _check("network connection")
        assert _orig_sendto is not None
        return _orig_sendto(self, data, *args)

    def sendmsg(self: socket.socket, buffers: object, *args: object) -> int:
        if getattr(self, "family", None) in (socket.AF_INET, socket.AF_INET6):
            _check("network connection")
        assert _orig_sendmsg is not None
        return _orig_sendmsg(self, buffers, *args)

    def getaddrinfo(host: object, port: object, *args: object, **kwargs: object) -> object:
        _check("DNS lookup")
        assert _orig_getaddrinfo is not None
        return _orig_getaddrinfo(host, port, *args, **kwargs)

    def gethostbyname(host: str) -> str:
        _check("DNS lookup")
        assert _orig_gethostbyname is not None
        return _orig_gethostbyname(host)

    def gethostbyname_ex(host: str) -> tuple[str, list[str], list[str]]:
        _check("DNS lookup")
        assert _orig_gethostbyname_ex is not None
        return _orig_gethostbyname_ex(host)

    def gethostbyaddr(host: str) -> tuple[str, list[str], list[str]]:
        _check("DNS lookup")
        assert _orig_gethostbyaddr is not None
        return _orig_gethostbyaddr(host)

    def run_in_executor(
        self: asyncio.BaseEventLoop, executor: object, func: object, *args: object, **kwargs: object
    ) -> object:
        # asyncio's getaddrinfo runs in the default executor; copy the context
        # so mediated effects stay mediated inside it (and host lookups stay
        # unmediated).
        assert _orig_run_in_executor is not None
        ctx = contextvars.copy_context()

        def run(*a: object, **kw: object) -> object:
            return ctx.run(func, *a, **kw)  # type: ignore[arg-type]

        return _orig_run_in_executor(self, executor, run, *args, **kwargs)

    def popen_init(self: subprocess.Popen[object], *args: object, **kwargs: object) -> None:
        _check("subprocess")
        assert _orig_popen_init is not None
        return _orig_popen_init(self, *args, **kwargs)

    def os_system(command: str) -> int:
        _check("subprocess")
        assert _orig_os_system is not None
        return _orig_os_system(command)

    socket.socket.connect = connect  # type: ignore[method-assign]
    socket.socket.connect_ex = connect_ex  # type: ignore[method-assign]
    if _orig_sendto is not None:
        socket.socket.sendto = sendto  # type: ignore[method-assign]
    if _orig_sendmsg is not None:
        socket.socket.sendmsg = sendmsg  # type: ignore[method-assign]
    socket.getaddrinfo = getaddrinfo  # type: ignore[assignment]
    socket.gethostbyname = gethostbyname
    socket.gethostbyname_ex = gethostbyname_ex
    socket.gethostbyaddr = gethostbyaddr
    asyncio.BaseEventLoop.run_in_executor = run_in_executor  # type: ignore[method-assign]
    subprocess.Popen.__init__ = popen_init  # type: ignore[method-assign]
    os.system = os_system  # type: ignore[assignment]
    _orig_os_procs = {}
    process_names = (
        "popen",
        "fork",
        "forkpty",
        "posix_spawn",
        "posix_spawnp",
        "spawnl",
        "spawnle",
        "spawnlp",
        "spawnlpe",
        "spawnv",
        "spawnve",
        "spawnvp",
        "spawnvpe",
        "execl",
        "execle",
        "execlp",
        "execlpe",
        "execv",
        "execve",
        "execvp",
        "execvpe",
        "startfile",
    )
    for name in process_names:
        original = getattr(os, name, None)
        if not callable(original):
            continue
        _orig_os_procs[name] = original

        def guarded(*args: object, _original: object = original, **kwargs: object) -> object:
            _check("subprocess")
            return _original(*args, **kwargs)  # type: ignore[operator]

        setattr(os, name, guarded)
    # ``os`` forwards most of these from the ``posix`` module at import time, so
    # patching ``os`` alone leaves ``import posix; posix.fork()`` unguarded.
    try:
        import posix
    except ImportError:
        posix = None
    if posix is not None:
        _orig_posix_procs = []
        for name in (*process_names, "system"):
            original = getattr(posix, name, None)
            if not callable(original):
                continue

            def guarded_posix(*args: object, _original: object = original, **kwargs: object) -> object:
                _check("subprocess")
                return _original(*args, **kwargs)  # type: ignore[operator]

            setattr(posix, name, guarded_posix)
            _orig_posix_procs.append((posix, name, original))
    try:
        import _posixsubprocess

        original_fork_exec = getattr(_posixsubprocess, "fork_exec", None)
        if callable(original_fork_exec):
            _orig_fork_exec = original_fork_exec

            def fork_exec(*args: object, **kwargs: object) -> object:
                _check("subprocess")
                return original_fork_exec(*args, **kwargs)

            _posixsubprocess.fork_exec = fork_exec  # type: ignore[attr-defined]
    except ImportError:
        pass
    try:
        import _winapi

        original_create = getattr(_winapi, "CreateProcess", None)
        if callable(original_create):
            _orig_create_process = original_create

            def create_process(*args: object, **kwargs: object) -> object:
                _check("subprocess")
                return original_create(*args, **kwargs)

            _winapi.CreateProcess = create_process  # type: ignore[attr-defined]
    except ImportError:
        pass
    _installed = True


def _uninstall() -> None:
    global _installed, _orig_connect, _orig_connect_ex, _orig_sendto, _orig_sendmsg
    global _orig_getaddrinfo, _orig_gethostbyname, _orig_gethostbyname_ex, _orig_gethostbyaddr
    global _orig_run_in_executor, _orig_popen_init, _orig_os_system, _orig_os_procs, _orig_posix_procs
    global _orig_fork_exec, _orig_create_process
    if not _installed:
        return
    if _orig_connect is not None:
        socket.socket.connect = _orig_connect  # type: ignore[method-assign]
    if _orig_connect_ex is not None:
        socket.socket.connect_ex = _orig_connect_ex  # type: ignore[method-assign]
    if _orig_sendto is not None:
        socket.socket.sendto = _orig_sendto  # type: ignore[method-assign]
    if _orig_sendmsg is not None:
        socket.socket.sendmsg = _orig_sendmsg  # type: ignore[method-assign]
    if _orig_getaddrinfo is not None:
        socket.getaddrinfo = _orig_getaddrinfo  # type: ignore[assignment]
    if _orig_gethostbyname is not None:
        socket.gethostbyname = _orig_gethostbyname
    if _orig_gethostbyname_ex is not None:
        socket.gethostbyname_ex = _orig_gethostbyname_ex
    if _orig_gethostbyaddr is not None:
        socket.gethostbyaddr = _orig_gethostbyaddr
    if _orig_run_in_executor is not None:
        asyncio.BaseEventLoop.run_in_executor = _orig_run_in_executor  # type: ignore[method-assign]
    if _orig_popen_init is not None:
        subprocess.Popen.__init__ = _orig_popen_init  # type: ignore[method-assign]
    if _orig_os_system is not None:
        os.system = _orig_os_system  # type: ignore[assignment]
    for name, original in _orig_os_procs.items():
        setattr(os, name, original)
    _orig_os_procs = {}
    for module, name, original in _orig_posix_procs:
        setattr(module, name, original)
    _orig_posix_procs = []
    if _orig_fork_exec is not None:
        import _posixsubprocess

        _posixsubprocess.fork_exec = _orig_fork_exec  # type: ignore[attr-defined]
        _orig_fork_exec = None
    if _orig_create_process is not None:
        import _winapi

        _winapi.CreateProcess = _orig_create_process  # type: ignore[attr-defined]
        _orig_create_process = None
    _orig_connect = None
    _orig_connect_ex = None
    _orig_sendto = None
    _orig_sendmsg = None
    _orig_getaddrinfo = None
    _orig_gethostbyname = None
    _orig_gethostbyname_ex = None
    _orig_gethostbyaddr = None
    _orig_run_in_executor = None
    _orig_popen_init = None
    _orig_os_system = None
    _installed = False


@contextlib.contextmanager
def strict(mode: Literal["refuse", "warn"] = "refuse") -> Iterator[None]:
    """Guard against direct network calls from host code.

    While active, opening an IPv4/IPv6 socket or launching a subprocess
    (``subprocess.Popen`` / ``os.system``) outside a Jackline-mediated effect
    raises :class:`UnmediatedCall` (``mode="refuse"``, the default) or emits
    :class:`UnmediatedCallWarning` (``mode="warn"``). Nested contexts work, and
    the patched methods are restored when the outermost context exits.
    """
    global _depth, _refuse, _warn
    if mode not in ("refuse", "warn"):
        raise ValueError("strict mode must be 'refuse' or 'warn'")
    with _lock:
        if _depth == 0:
            _install()
        _depth += 1
        if mode == "refuse":
            _refuse += 1
        else:
            _warn += 1
    try:
        yield
    finally:
        with _lock:
            if mode == "refuse":
                _refuse -= 1
            else:
                _warn -= 1
            _depth -= 1
            if _depth == 0:
                _uninstall()
