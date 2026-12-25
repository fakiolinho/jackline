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
import queue
import secrets
import struct
import threading
import time
import urllib.request
from collections import deque
from collections.abc import Iterator
from pathlib import Path
from typing import Any

__all__ = ["Span", "configure", "disable", "flush", "recent", "reset", "span"]

_lock = threading.Lock()
_enabled = False
_trace_path: Path | None = None
_capture_payloads = False
_spans: deque[dict[str, Any]] = deque(maxlen=10_000)
_otlp_endpoint: str | None = None
_otlp_headers: dict[str, str] = {}
_service_name = "jackline"
_otlp_queue: queue.Queue[dict[str, Any]] = queue.Queue()
_otlp_thread: threading.Thread | None = None

_trace_id: contextvars.ContextVar[str | None] = contextvars.ContextVar("jackline_trace_id", default=None)
_parent_span_id: contextvars.ContextVar[str | None] = contextvars.ContextVar("jackline_parent_span_id", default=None)
_run_id: contextvars.ContextVar[str | None] = contextvars.ContextVar("jackline_trace_run_id", default=None)

_MAX_JSON = 32_000


def configure(
    path: str | Path | None = None,
    *,
    capture_payloads: bool = True,
    enabled: bool = True,
    otlp_endpoint: str | None = None,
    otlp_headers: dict[str, str] | None = None,
    service_name: str = "jackline",
) -> None:
    """Enable span recording. ``path`` may be omitted to keep spans in memory.

    ``otlp_endpoint`` (or ``JACKLINE_TRACE_OTLP_ENDPOINT`` /
    ``OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`` / ``OTEL_EXPORTER_OTLP_ENDPOINT``)
    also exports each span as OTLP/HTTP protobuf; a collector base URL gets
    ``/v1/traces`` appended. ``otlp_headers`` or
    ``OTEL_EXPORTER_OTLP_HEADERS`` adds authentication/project headers.
    """
    global _enabled, _trace_path, _capture_payloads, _otlp_endpoint, _otlp_headers, _service_name
    with _lock:
        _enabled = enabled
        _trace_path = Path(path) if path is not None else None
        _capture_payloads = capture_payloads
        _otlp_endpoint = otlp_endpoint
        _otlp_headers = dict(otlp_headers or {})
        _service_name = service_name or "jackline"
        if _trace_path is not None:
            _trace_path.parent.mkdir(parents=True, exist_ok=True)


def disable() -> None:
    global _enabled
    with _lock:
        _enabled = False


def reset() -> None:
    """Clear configuration and in-memory spans (for tests)."""
    global _enabled, _trace_path, _capture_payloads, _otlp_endpoint, _otlp_headers
    with _lock:
        _enabled = False
        _trace_path = None
        _capture_payloads = False
        _otlp_endpoint = None
        _otlp_headers = {}
        while not _otlp_queue.empty():
            try:
                _otlp_queue.get_nowait()
                _otlp_queue.task_done()
            except queue.Empty:
                break
        _spans.clear()


def flush(timeout: float = 5.0) -> None:
    """Wait briefly for queued OTLP exports to be sent (useful in tests/shutdown)."""
    deadline = time.time() + timeout
    while _otlp_queue.unfinished_tasks > 0 and time.time() < deadline:
        time.sleep(0.01)


def recent() -> list[dict[str, Any]]:
    with _lock:
        return list(_spans)


def _env_otlp() -> str | None:
    for name in (
        "JACKLINE_TRACE_OTLP_ENDPOINT",
        "OTEL_EXPORTER_OTLP_TRACES_ENDPOINT",
        "OTEL_EXPORTER_OTLP_ENDPOINT",
    ):
        value = os.environ.get(name)
        if value:
            return value
    return None


def _otlp_url() -> str | None:
    endpoint = (_otlp_endpoint or _env_otlp() or "").strip()
    if not endpoint:
        return None
    if endpoint.endswith("/v1/traces"):
        return endpoint
    return endpoint.rstrip("/") + "/v1/traces"


def _headers() -> dict[str, str]:
    headers = {k: v for k, v in _otlp_headers.items()}
    for item in os.environ.get("OTEL_EXPORTER_OTLP_HEADERS", "").split(","):
        if "=" in item:
            key, value = item.split("=", 1)
            headers.setdefault(key.strip(), value.strip())
    headers.setdefault("content-type", "application/x-protobuf")
    return headers


def _active() -> bool:
    return _enabled or bool(os.environ.get("JACKLINE_TRACE_FILE")) or _otlp_url() is not None


def _sink_path() -> Path | None:
    if _trace_path is not None:
        return _trace_path
    value = os.environ.get("JACKLINE_TRACE_FILE")
    return Path(value) if value else None


def _payload_enabled() -> bool:
    override = os.environ.get("JACKLINE_TRACE_PAYLOADS")
    if override is not None:
        return override.strip().lower() in ("1", "true", "yes", "on")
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


def _varint(n: int) -> bytes:
    out = bytearray()
    n = max(0, int(n))
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def _tag(field: int, wire: int) -> bytes:
    return _varint((field << 3) | wire)


def _pb_varint(field: int, n: int) -> bytes:
    return _tag(field, 0) + _varint(n)


def _pb_fixed64(field: int, n: int) -> bytes:
    return _tag(field, 1) + struct.pack("<Q", int(n))


def _pb_double(field: int, n: float) -> bytes:
    return _tag(field, 1) + struct.pack("<d", float(n))


def _pb_bytes(field: int, data: bytes) -> bytes:
    return _tag(field, 2) + _varint(len(data)) + data


def _pb_str(field: int, text: str) -> bytes:
    return _pb_bytes(field, text.encode("utf-8"))


def _any_value(value: Any) -> bytes:
    if isinstance(value, bool):
        return _pb_varint(2, 1 if value else 0)
    if isinstance(value, int):
        return _pb_varint(3, value)
    if isinstance(value, float):
        return _pb_double(4, value)
    return _pb_str(1, value if isinstance(value, str) else json.dumps(value, ensure_ascii=False, default=str))


def _key_value(key: str, value: Any) -> bytes:
    return _pb_str(1, key) + _pb_bytes(2, _any_value(value))


def _otlp_span(record: dict[str, Any], service_name: str) -> bytes:
    trace_id = bytes.fromhex(str(record.get("trace_id", "")))
    span_id = bytes.fromhex(str(record.get("span_id", "")))
    body = _pb_bytes(1, trace_id) + _pb_bytes(2, span_id)
    parent = record.get("parent_span_id")
    if parent:
        try:
            body += _pb_bytes(4, bytes.fromhex(str(parent)))
        except ValueError:
            pass
    body += _pb_str(5, str(record.get("name", "")))
    body += _pb_varint(6, 1)  # SPAN_KIND_INTERNAL
    body += _pb_fixed64(7, int(record.get("start_ms") or 0) * 1_000_000)
    body += _pb_fixed64(8, int(record.get("end_ms") or 0) * 1_000_000)
    attrs = record.get("attributes") or {}
    for key, value in attrs.items():
        if value is not None:
            body += _pb_bytes(9, _key_value(str(key), value))
    status_code = 2 if record.get("status") == "ERROR" else 1
    status = _pb_varint(1, status_code)
    if record.get("error"):
        status += _pb_str(2, str(record["error"]))
    body += _pb_bytes(15, status)
    resource = _pb_bytes(1, _key_value("service.name", service_name))
    scope = _pb_str(1, "jackline") + _pb_str(2, "0.8")
    scope_spans = _pb_bytes(1, scope) + _pb_bytes(2, body)
    resource_spans = _pb_bytes(1, resource) + _pb_bytes(2, scope_spans)
    return _pb_bytes(1, resource_spans)


def _otlp_worker() -> None:
    while True:
        record = _otlp_queue.get()
        try:
            url = _otlp_url()
            if not url:
                continue
            request = urllib.request.Request(
                url,
                data=_otlp_span(record, _service_name),
                headers=_headers(),
                method="POST",
            )
            try:
                from .strict import mediated_effect

                with mediated_effect():
                    urllib.request.urlopen(request, timeout=2.0).read()
            except Exception:
                pass
        finally:
            _otlp_queue.task_done()


def _enqueue_otlp(record: dict[str, Any]) -> None:
    global _otlp_thread
    if _otlp_url() is None:
        return
    if _otlp_thread is None or not _otlp_thread.is_alive():
        _otlp_thread = threading.Thread(target=_otlp_worker, name="jackline-otlp", daemon=True)
        _otlp_thread.start()
    _otlp_queue.put(record)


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
        if self.input is not None:
            self.attributes.setdefault("input.value", json.dumps(self.input, ensure_ascii=False, default=str))
            self.attributes.setdefault("input.mime_type", "application/json")
        if self.output is not None:
            bounded_output = _bounded(self.output)
            if bounded_output is not None:
                self.attributes.setdefault("output.value", json.dumps(bounded_output, ensure_ascii=False, default=str))
                self.attributes.setdefault("output.mime_type", "application/json")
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
                    # Traces can hold prompts/tool payloads: create the file
                    # owner-only (0600) instead of the umask default.
                    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_APPEND, 0o600)
                    with os.fdopen(fd, "a", encoding="utf-8") as fh:
                        fh.write(json.dumps(payload, ensure_ascii=False, default=str) + "\n")
                except OSError:
                    pass
        _enqueue_otlp(payload)


def enrich_llm(span: Span, output: Any, target: str) -> None:
    """Attach OpenInference LLM metadata (provider, model, token counts)."""
    if not isinstance(output, dict):
        return
    model = output.get("model")
    if isinstance(model, str) and model:
        span.set_attribute("llm.model_name", model)
    provider = str(target).split(":", 1)[0].lower()
    provider = {
        "google": "google",
        "gemini": "google",
        "openai": "openai",
        "anthropic": "anthropic",
        "bedrock": "bedrock",
    }.get(provider, provider or "unknown")
    span.attributes.setdefault("llm.system", provider)
    usage = output.get("usage")
    if not isinstance(usage, dict):
        return
    prompt = usage.get("input_tokens", usage.get("prompt_tokens"))
    completion = usage.get("output_tokens", usage.get("completion_tokens"))
    cached = usage.get("cache_read_input_tokens")
    if cached is None:
        cached = usage.get("cached_tokens")
    if cached is None and isinstance(usage.get("input_tokens_details"), dict):
        cached = usage["input_tokens_details"].get("cached_tokens")
    if isinstance(prompt, (int, float)):
        span.set_attribute("llm.token_count.prompt", int(prompt))
    if isinstance(completion, (int, float)):
        span.set_attribute("llm.token_count.completion", int(completion))
    if isinstance(prompt, (int, float)) or isinstance(completion, (int, float)):
        span.set_attribute("llm.token_count.total", int(prompt or 0) + int(completion or 0))
    if isinstance(cached, (int, float)):
        span.set_attribute("llm.token_count.prompt_details.cache_read", int(cached))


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
