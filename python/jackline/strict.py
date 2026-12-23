"""Best-effort runtime guard against unmediated network and subprocess calls.

``jl.strict()`` patches ``socket.socket.connect``/``connect_ex``/``sendto``/
``sendmsg``, ``subprocess.Popen`` and ``os.system`` while it is active. Network
connections and subprocess launches during a Jackline-mediated effect (a tool,
model adapter, approver or reconciler) are allowed; ones opened by host code
outside one are refused or warned about. It is best-effort: native extensions,
already-open sockets/handles, threads that don't inherit the context and
non-Python code are not intercepted. Use a sandbox for hard isolation.
"""

from __future__ import annotations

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

_MEDIATED: contextvars.ContextVar[bool] = contextvars.ContextVar("jackline_mediated_effect", default=False)

_lock = threading.RLock()
_depth = 0
_refuse = 0
_warn = 0
_installed = False
_orig_connect = None
_orig_connect_ex = None
_orig_sendto = None
_orig_sendmsg = None
_orig_popen_init = None
_orig_os_system = None


@contextlib.contextmanager
def mediated_effect() -> Iterator[None]:
    """Internal: mark the current async context as inside a mediated effect."""
    token = _MEDIATED.set(True)
    try:
        yield
    finally:
        _MEDIATED.reset(token)


def _check(what: str) -> None:
    if _MEDIATED.get():
        return
    with _lock:
        refuse = _refuse > 0
    message = f"unmediated {what} outside a Jackline-mediated effect; call it through a Jackline tool or model adapter"
    if refuse:
        raise UnmediatedCall(message)
    warnings.warn(message, UnmediatedCallWarning, stacklevel=4)


def _install() -> None:
    global _installed, _orig_connect, _orig_connect_ex, _orig_sendto, _orig_sendmsg
    global _orig_popen_init, _orig_os_system
    if _installed:
        return
    _orig_connect = socket.socket.connect
    _orig_connect_ex = socket.socket.connect_ex
    _orig_sendto = socket.socket.sendto
    _orig_sendmsg = socket.socket.sendmsg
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
    socket.socket.sendto = sendto  # type: ignore[method-assign]
    socket.socket.sendmsg = sendmsg  # type: ignore[method-assign]
    subprocess.Popen.__init__ = popen_init  # type: ignore[method-assign]
    os.system = os_system  # type: ignore[assignment]
    _installed = True


def _uninstall() -> None:
    global _installed, _orig_connect, _orig_connect_ex, _orig_sendto, _orig_sendmsg
    global _orig_popen_init, _orig_os_system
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
    if _orig_popen_init is not None:
        subprocess.Popen.__init__ = _orig_popen_init  # type: ignore[method-assign]
    if _orig_os_system is not None:
        os.system = _orig_os_system  # type: ignore[assignment]
    _orig_connect = None
    _orig_connect_ex = None
    _orig_sendto = None
    _orig_sendmsg = None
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
