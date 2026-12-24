"""Lightweight OpenInference-shaped spans for local tracing and debugging.

Tracing is off unless ``jackline.telemetry.configure(...)`` is called or
``JACKLINE_TRACE_FILE`` is set. Spans are written as JSON lines with
OpenInference span kinds (``AGENT``, ``LLM``, ``TOOL``, ``RETRIEVER``,
``CHAIN``) and the fields the local Jackline devtools UI reads.
"""

from __future__ import annotations

import contextlib
import contextvars
import hashlib
import json
import os
import secrets
import threading
import time
from collections import deque
from collections.abc import Iterator
from pathlib import Path
from typing import Any

__all__ = ["Span", "configure", "disable", "recent", "reset", "span"]

_lock = threading.Lock()
_enabled = False
_trace_path: Path | None = None
_capture_payloads = True
_spans: deque[dict[str, Any]] = deque(maxlen=10_000)

_trace_id: contextvars.ContextVar[str | None] = contextvars.ContextVar("jackline_trace_id", default=None)
_parent_span_id: contextvars.ContextVar[str | None] = contextvars.ContextVar("jackline_parent_span_id", default=None)
_run_id: contextvars.ContextVar[str | None] = contextvars.ContextVar("jackline_trace_run_id", default=None)

_MAX_JSON = 32_000


def configure(
    path: str | Path | None = None,
    *,
    capture_payloads: bool = True,
    enabled: bool = True,
) -> None:
    """Enable span recording. ``path`` may be omitted to keep spans in memory."""
    global _enabled, _trace_path, _capture_payloads
    with _lock:
        _enabled = enabled
        _trace_path = Path(path) if path is not None else None
        _capture_payloads = capture_payloads
        if _trace_path is not None:
            _trace_path.parent.mkdir(parents=True, exist_ok=True)


def disable() -> None:
    global _enabled
    with _lock:
        _enabled = False


def reset() -> None:
    """Clear configuration and in-memory spans (for tests)."""
    global _enabled, _trace_path, _capture_payloads
    with _lock:
        _enabled = False
        _trace_path = None
        _capture_payloads = True
        _spans.clear()


def recent() -> list[dict[str, Any]]:
    with _lock:
        return list(_spans)


def _active() -> bool:
    return _enabled or bool(os.environ.get("JACKLINE_TRACE_FILE"))


def _sink_path() -> Path | None:
    if _trace_path is not None:
        return _trace_path
    value = os.environ.get("JACKLINE_TRACE_FILE")
    return Path(value) if value else None


def _payload_enabled() -> bool:
    if os.environ.get("JACKLINE_TRACE_PAYLOADS", "1").lower() in ("0", "false", "no"):
        return False
    return _capture_payloads


def _jsonable(value: Any) -> Any:
    if value is None or isinstance(value, (bool, int, float, str)):
        return value
    if isinstance(value, dict):
        return {str(k): _jsonable(v) for k, v in value.items()}
    if isinstance(value, (list, tuple)):
        return [_jsonable(v) for v in value]
    try:
        return json.loads(json.dumps(value, default=str))
    except Exception:
        return repr(value)


def _bounded(value: Any) -> Any:
    if not _payload_enabled() or value is None:
        return None
    data = _jsonable(value)
    text = json.dumps(data, ensure_ascii=False, default=str)
    if len(text) <= _MAX_JSON:
        return data
    return text[: _MAX_JSON - 1] + "…"


def value_of(handle: Any) -> Any:
    """Read a handle for tracing without changing its labels or context."""
    if handle is None:
        return None
    if hasattr(handle, "_resolve"):
        try:
            return handle._resolve()
        except Exception:
            return None
    return handle


class Span:
    def __init__(
        self,
        name: str,
        kind: str,
        *,
        run_id: str | None = None,
        trace_id: str | None = None,
        span_id: str | None = None,
        parent_span_id: str | None = None,
        input: Any = None,
        attributes: dict[str, Any] | None = None,
    ):
        self.name = name
        self.kind = kind.upper()
        self.run_id = run_id or _run_id.get()
        self.trace_id = trace_id or _trace_id.get() or secrets.token_hex(16)
        self.span_id = span_id or secrets.token_hex(8)
        self.parent_span_id = parent_span_id if parent_span_id is not None else _parent_span_id.get()
        self.start_ms = int(time.time() * 1000)
        self.end_ms = self.start_ms
        self.status = "OK"
        self.error: str | None = None
        self.input = _bounded(input)
        self.output: Any = None
        self.attributes: dict[str, Any] = {
            "openinference.span.kind": self.kind,
            "session.id": self.run_id,
            **(attributes or {}),
        }
        self._recorded = False

    def set_attribute(self, key: str, value: Any) -> None:
        self.attributes[key] = _jsonable(value)

    def set_status(self, status: str, error: str | None = None) -> None:
        self.status = status.upper()
        self.error = error

    def record(self) -> None:
        if self._recorded:
            return
        self._recorded = True
        self.end_ms = int(time.time() * 1000)
        payload = {
            "trace_id": self.trace_id,
            "span_id": self.span_id,
            "parent_span_id": self.parent_span_id,
            "name": self.name,
            "kind": self.kind,
            "start_ms": self.start_ms,
            "end_ms": self.end_ms,
            "duration_ms": max(0, self.end_ms - self.start_ms),
            "status": self.status,
            "error": self.error,
            "run_id": self.run_id,
            "input": self.input,
            "output": _bounded(self.output),
            "attributes": self.attributes,
        }
        with _lock:
            _spans.append(payload)
            path = _sink_path()
            if path is not None:
                try:
                    path.parent.mkdir(parents=True, exist_ok=True)
                    with path.open("a", encoding="utf-8") as fh:
                        fh.write(json.dumps(payload, ensure_ascii=False, default=str) + "\n")
                except OSError:
                    pass


@contextlib.contextmanager
def span(
    name: str,
    *,
    kind: str = "CHAIN",
    run_id: str | None = None,
    input: Any = None,
    output: Any = None,
    attributes: dict[str, Any] | None = None,
) -> Iterator[Span]:
    """Record one nested OpenInference-shaped span while debugging locally."""
    if not _active():
        yield Span(name, kind, run_id=run_id, input=input, attributes=attributes)
        return
    s = Span(name, kind, run_id=run_id, input=input, attributes=attributes)
    trace_token = _trace_id.set(s.trace_id)
    parent_token = _parent_span_id.set(s.span_id)
    try:
        yield s
        if s.output is None and output is not None:
            s.output = output
    except BaseException as exc:
        s.set_status("ERROR", f"{type(exc).__name__}: {exc}")
        raise
    finally:
        s.record()
        _parent_span_id.reset(parent_token)
        _trace_id.reset(trace_token)


@contextlib.contextmanager
def run_span(run: Any, agent: Any, args: list[Any]) -> Iterator[Span]:
    if not _active():
        yield Span("run", "AGENT", run_id=getattr(run, "run_id", None))
        return
    run_id = getattr(run, "run_id", None)
    agent_name = getattr(agent, "__qualname__", getattr(agent, "__name__", "agent"))
    attrs = {
        "jackline.run_id": run_id,
        "jackline.mode": getattr(run, "mode", None),
        "jackline.agent": agent_name,
        "session.id": run_id,
    }
    with span(
        f"run {run_id}",
        kind="AGENT",
        run_id=run_id,
        input=args,
        attributes=attrs,
    ) as s:
        run_token = _run_id.set(run_id)
        try:
            yield s
        finally:
            _run_id.reset(run_token)


@contextlib.contextmanager
def effect_span(run: Any, effect_kind: str, target: str, args: Any, kwargs: dict[str, Any]) -> Iterator[Span]:
    if not _active():
        yield Span(target, "CHAIN", run_id=getattr(run, "run_id", None))
        return
    kind = {"llm": "LLM", "tool": "TOOL"}.get(effect_kind, "CHAIN")
    attrs: dict[str, Any] = {
        "jackline.run_id": getattr(run, "run_id", None),
        "jackline.mode": getattr(run, "mode", None),
        "jackline.effect_kind": effect_kind,
        "jackline.target": target,
    }
    if effect_kind == "llm":
        attrs["llm.model_name"] = target
    if effect_kind == "tool":
        attrs["tool.name"] = target
    with span(
        f"{effect_kind}:{target}", kind=kind, run_id=getattr(run, "run_id", None), input=args, attributes=attrs
    ) as s:
        try:
            yield s
        finally:
            pass


def hex_id(text: str) -> str:
    return hashlib.sha256(text.encode()).hexdigest()[:16]
