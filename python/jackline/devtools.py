"""Local Jackline trace/devtools server.

Serves a loopback-only web UI and a small read-only JSON API over local trace
files (``JACKLINE_TRACE_FILE`` / ``jl.telemetry``) and a Jackline journal.
Applications can embed the UI in a side drawer with an iframe or the supplied
``<jackline-devtools>`` custom element.
"""

from __future__ import annotations

import json
import os
import signal
import socket
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any
from urllib.error import HTTPError
from urllib.parse import parse_qs, quote, unquote, urlparse, urlsplit
from urllib.request import HTTPRedirectHandler, Request, build_opener, urlopen

from . import annotations as _annotations
from . import journal as _journal
from . import postmortem as _postmortem
from ._filelock import file_lock

__all__ = ["create_server", "serve"]


def _secret_env(name: str | None) -> str | None:
    if not name:
        return None
    value = os.environ.get(name)
    if value and value.strip():
        return value.strip()
    path = os.environ.get(f"{name}_FILE")
    if path:
        try:
            text = Path(path).read_text(encoding="utf-8").strip()
        except OSError:
            return None
        return text or None
    return None


def _normalize_gateway_url(gateway_url: str | None) -> str | None:
    if gateway_url is None:
        return None
    value = gateway_url.strip().rstrip("/")
    if not value:
        return None
    if any(ch.isspace() or ord(ch) < 32 for ch in value):
        raise ValueError("--gateway-url must not contain whitespace or control characters")
    parsed = urlsplit(value)
    if parsed.scheme not in ("http", "https") or not parsed.hostname:
        raise ValueError("--gateway-url must start with http:// or https://")
    if parsed.query or parsed.fragment or parsed.username or parsed.password:
        raise ValueError("--gateway-url must be a base URL without credentials, query or fragment")
    if parsed.scheme == "http" and parsed.hostname.lower() not in ("127.0.0.1", "localhost", "::1"):
        raise ValueError(
            "--gateway-url must use https:// for non-loopback hosts (the admin key is sent as a Bearer token)"
        )
    return value


class _NoRedirect(HTTPRedirectHandler):
    """Refuse redirects so the admin key is never forwarded to another origin."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):  # type: ignore[no-untyped-def]
        return None


def _load_spans(path: str | Path | None) -> list[dict[str, Any]]:
    if path is None:
        value = os.environ.get("JACKLINE_TRACE_FILE")
        if not value:
            return []
        path = value
    file = Path(path)
    if not file.is_file():
        return []
    spans: list[dict[str, Any]] = []
    for line in file.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            item = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(item, dict) and item.get("span_id"):
            spans.append(item)
    return spans


_INGEST_LOCK = threading.Lock()


def _otlp_attr_value(value: Any) -> Any:
    if not isinstance(value, dict):
        return value
    if "stringValue" in value:
        return value["stringValue"]
    if "boolValue" in value:
        return bool(value["boolValue"])
    if "doubleValue" in value:
        try:
            return float(value["doubleValue"])
        except (TypeError, ValueError):
            return value["doubleValue"]
    if "intValue" in value:
        try:
            return int(str(value["intValue"]))
        except (TypeError, ValueError):
            return value["intValue"]
    if "arrayValue" in value:
        inner = value["arrayValue"]
        values = inner.get("values") if isinstance(inner, dict) else None
        return [_otlp_attr_value(v) for v in values] if isinstance(values, list) else []
    if "kvlistValue" in value:
        inner = value["kvlistValue"]
        values = inner.get("values") if isinstance(inner, dict) else None
        return _otlp_attributes(values if isinstance(values, list) else [])
    if "bytesValue" in value:
        return value["bytesValue"]
    return value


def _otlp_attributes(items: Any) -> dict[str, Any]:
    out: dict[str, Any] = {}
    if isinstance(items, list):
        for item in items:
            if isinstance(item, dict) and "key" in item:
                out[str(item["key"])] = _otlp_attr_value(item.get("value"))
    return out


def _ns_to_ms(value: Any, fallback: int = 0) -> int:
    try:
        return int(str(value)) // 1_000_000
    except (TypeError, ValueError):
        return fallback


def _maybe_json(value: Any) -> Any:
    if isinstance(value, str) and value[:1] in "[{":
        try:
            return json.loads(value)
        except json.JSONDecodeError:
            return value
    return value


def _otlp_json_spans(payload: Any) -> list[dict[str, Any]]:
    if not isinstance(payload, dict):
        raise ValueError("OTLP payload must be a JSON object")
    resource_spans = payload.get("resourceSpans", [])
    if not isinstance(resource_spans, list):
        raise ValueError("OTLP resourceSpans must be a list")
    out: list[dict[str, Any]] = []
    for resource_span in resource_spans:
        if not isinstance(resource_span, dict):
            continue
        resource = resource_span.get("resource")
        resource_attrs = _otlp_attributes(resource.get("attributes", []) if isinstance(resource, dict) else [])
        scope_spans = resource_span.get("scopeSpans", [])
        if not isinstance(scope_spans, list):
            continue
        for scope_span in scope_spans:
            if not isinstance(scope_span, dict):
                continue
            for raw in scope_span.get("spans", []) or []:
                if not isinstance(raw, dict):
                    continue
                trace_id = str(raw.get("traceId") or "")
                span_id = str(raw.get("spanId") or "")
                if not trace_id or not span_id:
                    continue
                attrs = _otlp_attributes(raw.get("attributes", []))
                if "service.name" in resource_attrs:
                    attrs.setdefault("service.name", resource_attrs["service.name"])
                kind = str(attrs.get("openinference.span.kind") or "CHAIN").upper()
                start_ms = _ns_to_ms(raw.get("startTimeUnixNano"), 0)
                end_ms = _ns_to_ms(raw.get("endTimeUnixNano"), start_ms)
                status_obj = raw.get("status") if isinstance(raw.get("status"), dict) else {}
                code = status_obj.get("code")
                is_error = str(code).upper() in ("STATUS_CODE_ERROR", "2", "ERROR")
                error = str(status_obj.get("message") or "") if is_error else None
                parent = raw.get("parentSpanId")
                parent_id = str(parent) if parent else None
                run_id = attrs.get("jackline.run_id") or attrs.get("session.id")
                out.append(
                    {
                        "trace_id": trace_id,
                        "span_id": span_id,
                        "parent_span_id": parent_id,
                        "name": str(raw.get("name") or "span"),
                        "kind": kind,
                        "start_ms": start_ms,
                        "end_ms": end_ms,
                        "duration_ms": max(0, end_ms - start_ms),
                        "status": "ERROR" if is_error else "OK",
                        "error": error,
                        "run_id": run_id if isinstance(run_id, str) else None,
                        "input": _maybe_json(attrs.get("input.value")),
                        "output": _maybe_json(attrs.get("output.value")),
                        "attributes": attrs,
                        "ingested_from": "otlp-json",
                    }
                )
    return out


def _trace_metadata(
    annotations_path: Any, evals: Any, spans: list[dict[str, Any]]
) -> tuple[list[dict[str, Any]], list[dict[str, Any]]]:
    """Annotations and eval results for overlaying on trace summaries."""
    annotations: list[dict[str, Any]] = []
    try:
        annotations = _annotations.all(annotations_path or _annotations.default_path(None))
    except Exception:
        annotations = []
    reports: list[dict[str, Any]] = []
    try:
        reports = _eval_reports(evals)
    except Exception:
        reports = []
    return annotations, reports


def _trace_overlay(
    trace_id: str,
    run_id: str | None,
    spans: list[dict[str, Any]],
    annotations: list[dict[str, Any]],
    evals: list[dict[str, Any]],
) -> dict[str, Any]:
    span_ids = {str(s.get("span_id")) for s in spans if s.get("span_id")}
    labels: list[str] = []
    statuses: list[str] = []
    for ann in annotations:
        matches = (
            (run_id and ann.get("run_id") == run_id)
            or ann.get("trace_id") == trace_id
            or (ann.get("span_id") in span_ids)
        )
        if not matches:
            continue
        label = ann.get("adjudicated_label") or ann.get("label")
        if label and str(label) not in labels:
            labels.append(str(label))
        status = str(ann.get("status") or "open")
        if status not in statuses:
            statuses.append(status)
    eval_passed = 0
    eval_failed = 0
    eval_names: list[str] = []
    for report in evals:
        report_cases = report.get("cases") or []
        matched = [c for c in report_cases if isinstance(c, dict) and run_id and c.get("run_id") == run_id]
        if not matched:
            continue
        if report.get("name") and str(report["name"]) not in eval_names:
            eval_names.append(str(report["name"]))
        for case in matched:
            if case.get("passed"):
                eval_passed += 1
            else:
                eval_failed += 1
    return {
        "annotation_labels": labels,
        "annotation_statuses": statuses,
        "annotation_count": len(labels),
        "eval_passed": eval_passed,
        "eval_failed": eval_failed,
        "eval_reports": eval_names,
    }


def _span_matches(span: dict[str, Any], query: str) -> bool:
    attrs = span.get("attributes") if isinstance(span.get("attributes"), dict) else {}
    hay = " ".join(
        str(v)
        for v in (
            span.get("name"),
            span.get("kind"),
            span.get("run_id"),
            span.get("trace_id"),
            span.get("error"),
            attrs.get("tool.name"),
            attrs.get("gen_ai.tool.name"),
            attrs.get("llm.model_name"),
            attrs.get("openinference.span.kind"),
        )
        if v is not None
    ).lower()
    return query in hay


def _filter_traces(
    summaries: list[dict[str, Any]],
    spans: list[dict[str, Any]],
    params: dict[str, list[str]],
) -> list[dict[str, Any]]:
    query = (params.get("q") or [""])[0].strip().lower()
    status = (params.get("status") or [""])[0].strip().lower()
    kind = (params.get("kind") or [""])[0].strip().upper()
    tool = (params.get("tool") or [""])[0].strip()
    run_id = (params.get("run_id") or [""])[0].strip()
    annotation = (params.get("annotation") or [""])[0].strip()
    eval_filter = (params.get("eval") or [""])[0].strip().lower()
    annotated = (params.get("annotated") or [""])[0].strip().lower()
    by_trace: dict[str, list[dict[str, Any]]] = {}
    for span in spans:
        by_trace.setdefault(str(span.get("trace_id", "unknown")), []).append(span)
    out = []
    for summary in summaries:
        trace_id = summary["trace_id"]
        items = by_trace.get(trace_id, [])
        if status == "error" and not summary.get("has_error"):
            continue
        if status == "ok" and summary.get("has_error"):
            continue
        if kind and kind not in {str(k).upper() for k in summary.get("kinds", [])}:
            continue
        if run_id and summary.get("run_id") != run_id:
            continue
        if tool:
            tools = {
                str(
                    (s.get("attributes") or {}).get("tool.name")
                    or (s.get("attributes") or {}).get("gen_ai.tool.name")
                    or ""
                )
                for s in items
            }
            if tool not in tools:
                continue
        if annotation and annotation not in summary.get("annotation_labels", []):
            continue
        if annotated in ("1", "true", "yes") and not summary.get("annotation_count"):
            continue
        if annotated in ("0", "false", "no") and summary.get("annotation_count"):
            continue
        if eval_filter == "fail" and not summary.get("eval_failed"):
            continue
        if eval_filter == "pass" and not summary.get("eval_passed"):
            continue
        if query and not query_in_summary(summary, items, query):
            continue
        out.append(summary)
    return out


def query_in_summary(summary: dict[str, Any], spans: list[dict[str, Any]], query: str) -> bool:
    if (
        query
        in " ".join(
            str(summary.get(k) or "") for k in ("name", "run_id", "trace_id", "annotation_labels", "kinds")
        ).lower()
    ):
        return True
    return any(_span_matches(span, query) for span in spans)


def _trace_summaries(
    spans: list[dict[str, Any]],
    annotations: list[dict[str, Any]] | None = None,
    evals: list[dict[str, Any]] | None = None,
) -> list[dict[str, Any]]:
    groups: dict[str, list[dict[str, Any]]] = {}
    for span in spans:
        groups.setdefault(str(span.get("trace_id", "unknown")), []).append(span)
    out = []
    for trace_id, items in groups.items():
        items.sort(key=lambda s: (s.get("start_ms") or 0, s.get("end_ms") or 0))
        roots = [s for s in items if not s.get("parent_span_id")]
        root = roots[0] if roots else items[0]
        start = min((s.get("start_ms") or 0) for s in items)
        end = max((s.get("end_ms") or 0) for s in items)
        summary = {
            "trace_id": trace_id,
            "name": root.get("name") or trace_id,
            "run_id": root.get("run_id"),
            "start_ms": start,
            "end_ms": end,
            "duration_ms": max(0, end - start),
            "span_count": len(items),
            "has_error": any(s.get("status") == "ERROR" for s in items),
            "kinds": sorted({str(s.get("kind") or "CHAIN") for s in items}),
        }
        summary.update(_trace_overlay(trace_id, summary.get("run_id"), items, annotations or [], evals or []))
        out.append(summary)
    out.sort(key=lambda t: t["start_ms"], reverse=True)
    return out


def _span_key(span: dict[str, Any], counts: dict[str, int]) -> str:
    base = f"{span.get('kind') or 'CHAIN'}:{span.get('name') or ''}"
    index = counts.get(base, 0)
    counts[base] = index + 1
    return f"{base}#{index}"


def _semantic_attributes(attributes: Any) -> dict[str, Any]:
    if not isinstance(attributes, dict):
        return {}
    ignored = {
        "jackline.run_id",
        "jackline.mode",
        "jackline.effect_kind",
        "jackline.target",
        "session.id",
        "input.value",
        "input.mime_type",
        "output.value",
        "output.mime_type",
    }
    return {k: v for k, v in attributes.items() if k not in ignored and not str(k).startswith("jackline.")}


def _span_summary(span: dict[str, Any] | None) -> dict[str, Any] | None:
    if span is None:
        return None
    return {
        "span_id": span.get("span_id"),
        "name": span.get("name"),
        "kind": span.get("kind"),
        "status": span.get("status"),
        "error": span.get("error"),
        "duration_ms": span.get("duration_ms"),
        "input": span.get("input"),
        "output": span.get("output"),
        "attributes": _semantic_attributes(span.get("attributes")),
    }


def _diff_traces(left: list[dict[str, Any]], right: list[dict[str, Any]]) -> dict[str, Any]:
    left_counts: dict[str, int] = {}
    right_counts: dict[str, int] = {}
    left_by_key = {_span_key(s, left_counts): s for s in left}
    right_by_key = {_span_key(s, right_counts): s for s in right}
    keys = list(left_by_key)
    keys.extend(k for k in right_by_key if k not in left_by_key)
    rows = []
    counts = {"added": 0, "removed": 0, "changed": 0, "same": 0}
    for key in keys:
        left_span = left_by_key.get(key)
        right_span = right_by_key.get(key)
        if left_span is None:
            status, changes = "added", ["added"]
        elif right_span is None:
            status, changes = "removed", ["removed"]
        else:
            changes = []
            for field in ("status", "error", "input", "output"):
                if left_span.get(field) != right_span.get(field):
                    changes.append(field)
            if _semantic_attributes(left_span.get("attributes")) != _semantic_attributes(right_span.get("attributes")):
                changes.append("attributes")
            status = "changed" if changes else "same"
        counts[status] += 1
        rows.append(
            {
                "key": key,
                "status": status,
                "changes": changes,
                "left": _span_summary(left_span),
                "right": _span_summary(right_span),
            }
        )
    return {"rows": rows, "summary": counts, "left_spans": len(left), "right_spans": len(right)}


def _journal_runs(journal_path: str | Path | None) -> list[dict[str, Any]]:
    if journal_path is None:
        return []
    path = Path(journal_path)
    if not path.is_file():
        return []
    try:
        run_ids = _journal.runs(journal=path)
    except Exception:
        return []
    out = []
    for run_id in run_ids:
        try:
            entries = _journal.entries(run_id, journal=path)
        except Exception as exc:
            out.append({"run_id": run_id, "status": "tampered", "error": str(exc), "effects": 0})
            continue
        ended = [e for e in entries if e.get("kind") == "run_ended"]
        intent = [e for e in entries if e.get("kind") == "intent"]
        out.append(
            {
                "run_id": run_id,
                "status": ended[-1].get("status") if ended else "running",
                "effects": len(intent),
                "started_ms": entries[0].get("started_at_ms") if entries else None,
            }
        )
    out.sort(key=lambda r: r.get("started_ms") or 0, reverse=True)
    return out


def _journal_entries(journal_path: str | Path | None, run_id: str) -> list[dict[str, Any]]:
    if journal_path is None:
        return []
    return _journal.entries(run_id, journal=journal_path)


def _eval_reports(evals: Any) -> list[dict[str, Any]]:
    if not evals:
        return []
    raw_values = [evals] if isinstance(evals, (str, Path)) else list(evals)
    files: list[Path] = []
    for raw in raw_values:
        path = Path(raw)
        if path.is_dir():
            files.extend(sorted(path.glob("*.json")))
        elif path.is_file():
            files.append(path)
    reports: list[tuple[float, dict[str, Any]]] = []
    for file in files:
        try:
            data = json.loads(file.read_text(encoding="utf-8"))
            mtime = file.stat().st_mtime
        except (OSError, json.JSONDecodeError):
            continue
        if not isinstance(data, dict) or not isinstance(data.get("cases"), list):
            continue
        cases = [c for c in data["cases"] if isinstance(c, dict)]
        passed = data.get("passed")
        failed = data.get("failed")
        if not isinstance(passed, int):
            passed = sum(1 for c in cases if c.get("passed"))
        if not isinstance(failed, int):
            failed = sum(1 for c in cases if not c.get("passed"))
        reports.append(
            (
                mtime,
                {
                    "name": str(data.get("name") or file.stem),
                    "path": str(file),
                    "total": int(data.get("total", len(cases))) if isinstance(data.get("total"), int) else len(cases),
                    "passed": passed,
                    "failed": failed,
                    "comparison": data.get("comparison"),
                    "cases": cases,
                },
            )
        )
    reports.sort(key=lambda item: item[0], reverse=True)
    return [report for _, report in reports]


def _online_evals(online_evals: Any) -> dict[str, Any]:
    if not online_evals:
        return {"rules": [], "records": [], "total": 0, "files": []}
    raw_values = [online_evals] if isinstance(online_evals, (str, Path)) else list(online_evals)
    files: list[Path] = []
    for raw in raw_values:
        path = Path(raw)
        if path.is_dir():
            files.extend(sorted(path.glob("*.jsonl")))
        elif path.is_file():
            files.append(path)
    records: list[dict[str, Any]] = []
    seen: set[str] = set()
    for file in files:
        key = str(file.resolve())
        if key in seen:
            continue
        seen.add(key)
        try:
            lines = file.read_text(encoding="utf-8", errors="replace").splitlines()
        except OSError:
            continue
        for line in lines:
            line = line.strip()
            if not line:
                continue
            try:
                record = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(record, dict) and record.get("type") == "jackline.online_eval/1":
                item = dict(record)
                item["source"] = str(file)
                records.append(item)
    records.sort(key=lambda r: int(r.get("at_ms") or 0), reverse=True)
    rules: dict[tuple[str, str], dict[str, Any]] = {}
    for record in records:
        rule_set = str(record.get("rule_set") or "")
        rule_id = str(record.get("rule_id") or "?")
        entry = rules.setdefault(
            (rule_set, rule_id),
            {
                "rule_set": rule_set,
                "rule_id": rule_id,
                "total": 0,
                "passed": 0,
                "failed": 0,
                "last_at_ms": 0,
                "last_run_id": None,
            },
        )
        entry["total"] += 1
        if record.get("passed"):
            entry["passed"] += 1
        else:
            entry["failed"] += 1
        at_ms = int(record.get("at_ms") or 0)
        if at_ms >= entry["last_at_ms"]:
            entry["last_at_ms"] = at_ms
            entry["last_run_id"] = record.get("run_id")
    summaries = []
    for entry in rules.values():
        entry["pass_rate"] = round(entry["passed"] / entry["total"], 4) if entry["total"] else 0.0
        summaries.append(entry)
    summaries.sort(key=lambda e: (-e["failed"], e["rule_set"], e["rule_id"]))
    return {
        "rules": summaries,
        "records": records[:200],
        "total": len(records),
        "files": [str(f) for f in files],
    }


def _datasets(datasets: Any) -> list[dict[str, Any]]:
    if not datasets:
        return []
    from . import evals as _evals

    raw_values = [datasets] if isinstance(datasets, (str, Path)) else list(datasets)
    files: list[Path] = []
    for raw in raw_values:
        path = Path(raw)
        if path.is_dir():
            files.extend(sorted(path.glob("*.json")))
            files.extend(sorted(path.glob("*.jsonl")))
        elif path.is_file():
            files.append(path)
    seen: set[str] = set()
    out: list[dict[str, Any]] = []
    for file in files:
        key = str(file.resolve())
        if key in seen:
            continue
        seen.add(key)
        try:
            name, cases = _evals.load_cases(file)
        except Exception:
            continue
        out.append({"name": name, "path": str(file), "total": len(cases), "cases": cases})
    out.sort(key=lambda d: (d["name"], d["path"]))
    return out


def _handler(
    journal_path: str | Path | None,
    traces_path: str | Path | None,
    annotations_path: str | Path | None = None,
    evals: Any = None,
    online_evals: Any = None,
    agent: Any = None,
    model: Any = None,
    playground_budget_usd: float | None = None,
    datasets: Any = None,
    gateway_url: str | None = None,
    admin_key_env: str = "JACKLINE_ADMIN_KEY",
):
    class Handler(BaseHTTPRequestHandler):
        server_version = "JacklineDevtools/1"
        # Bound idle/slow clients so a local straggler can't pin a thread forever.
        timeout = 30

        def log_message(self, format: str, *args: Any) -> None:
            return

        def _host_allowed(self) -> bool:
            """Refuse requests whose Host isn't a loopback name on this server.

            Binding to loopback alone doesn't stop DNS rebinding: a web page can
            resolve its own hostname to 127.0.0.1 and send requests with that
            Host. Requiring the Host the server was started under closes it.
            """
            raw = (self.headers.get("host") or "").strip().lower()
            if not raw:
                return False
            if raw.startswith("["):
                end = raw.find("]")
                if end == -1:
                    return False
                name = raw[1:end]
                rest = raw[end + 1 :]
                if rest == "":
                    port: int | None = None
                elif rest.startswith(":") and rest[1:].isdigit():
                    port = int(rest[1:])
                else:
                    return False
            elif ":" in raw:
                name, _, port_text = raw.rpartition(":")
                if not port_text.isdigit():
                    return False
                port = int(port_text)
            else:
                name, port = raw, None
            if name not in ("127.0.0.1", "localhost", "::1"):
                return False
            bound_port = int(self.server.server_address[1])
            if port is None:
                return bound_port == 80
            return port == bound_port

        def _reject_bad_host(self) -> bool:
            if self._host_allowed():
                return False
            self._json({"error": "forbidden Host header; use a loopback address"}, 403)
            return True

        def _send(self, status: int, body: bytes, content_type: str) -> None:
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.end_headers()
            self.wfile.write(body)

        def _json(self, value: Any, status: int = 200) -> None:
            self._send(status, json.dumps(value, ensure_ascii=False).encode("utf-8"), "application/json; charset=utf-8")

        def _same_origin(self) -> bool:
            origin = self.headers.get("origin")
            if not origin:
                return True
            parsed = urlparse(origin)
            host = self.headers.get("host") or ""
            return parsed.scheme in ("http", "https") and bool(host) and parsed.netloc == host

        def _gateway_proxy(self, method: str, path: str, payload: Any = None) -> None:
            if not gateway_url:
                self._json(
                    {
                        "error": "gateway approvals proxy is disabled; start jackline ui with --gateway-url and --admin-key-env"
                    },
                    503,
                )
                return
            key = _secret_env(admin_key_env)
            if not key:
                self._json(
                    {
                        "error": f"admin key env {admin_key_env} (or {admin_key_env}_FILE) isn't set on the devtools server"
                    },
                    503,
                )
                return
            data = json.dumps(payload).encode("utf-8") if payload is not None else None
            headers = {"Authorization": f"Bearer {key}"}
            if data is not None:
                headers["Content-Type"] = "application/json"
            req = Request(f"{gateway_url}{path}", data=data, headers=headers, method=method)
            opener = build_opener(_NoRedirect())
            try:
                with opener.open(req, timeout=10) as resp:
                    status, raw = resp.status, resp.read()
            except HTTPError as exc:
                status, raw = exc.code, exc.read()
            except Exception as exc:
                self._json({"error": f"can't reach the gateway approvals API: {exc}"}, 502)
                return
            try:
                value = json.loads(raw.decode("utf-8")) if raw else {}
            except (UnicodeDecodeError, json.JSONDecodeError):
                value = {"error": raw.decode("utf-8", "replace")}
            self._json(value, status)

        def _ingest_otlp(self, length: int) -> None:
            content_type = (self.headers.get("content-type") or "").lower()
            if "application/x-protobuf" in content_type:
                self._json(
                    {"error": 'OTLP JSON only: configure the exporter with format = "json"'},
                    415,
                )
                return
            try:
                raw = self.rfile.read(length)
                payload = json.loads(raw.decode("utf-8"))
                spans = _otlp_json_spans(payload)
            except (UnicodeDecodeError, json.JSONDecodeError, ValueError) as exc:
                self._json({"error": f"invalid OTLP JSON: {exc}"}, 400)
                return
            sink = Path(traces_path) if traces_path is not None else None
            if sink is None:
                value = os.environ.get("JACKLINE_TRACE_FILE")
                sink = Path(value) if value else None
            if sink is None:
                self._json({"error": "devtools has no trace file; start it with --traces FILE"}, 503)
                return
            if spans:
                lines = "".join(json.dumps(span, ensure_ascii=False) + "\n" for span in spans)
                with _INGEST_LOCK:
                    sink.parent.mkdir(parents=True, exist_ok=True)
                    with sink.open("a", encoding="utf-8") as fh:
                        fh.write(lines)
            self._json({"accepted": len(spans)}, 200)

        def do_POST(self) -> None:
            if self._reject_bad_host():
                return
            parsed = urlparse(self.path)
            if parsed.path in ("/v1/traces", "/api/otlp/traces", "/v1/logs"):
                if not self._same_origin():
                    self._json({"error": "cross-origin trace writes are not allowed"}, 403)
                    return
                try:
                    length = int(self.headers.get("content-length") or 0)
                except ValueError:
                    length = 0
                if length <= 0 or length > 16 * 1024 * 1024:
                    self._json({"error": "OTLP body is too large or empty"}, 400)
                    return
                if parsed.path == "/v1/logs":
                    # Drain the body and accept logs; the local UI renders spans.
                    self.rfile.read(length)
                    self._json({"accepted": 0}, 200)
                    return
                self._ingest_otlp(length)
                return
            if parsed.path == "/api/playground":
                if not self._same_origin():
                    self._json({"error": "cross-origin playground writes are not allowed"}, 403)
                    return
                if agent is None:
                    self._json(
                        {"error": "playground is disabled; start jackline ui with --agent module:function"},
                        503,
                    )
                    return
                try:
                    length = int(self.headers.get("content-length") or 0)
                except ValueError:
                    length = 0
                if length <= 0 or length > 256 * 1024:
                    self._json({"error": "playground body is too large or empty"}, 400)
                    return
                try:
                    body = json.loads(self.rfile.read(length).decode("utf-8"))
                except (UnicodeDecodeError, json.JSONDecodeError):
                    self._json({"error": "playground body must be JSON"}, 400)
                    return
                if not isinstance(body, dict) or not isinstance(body.get("run_id"), str) or not body["run_id"].strip():
                    self._json({"error": "playground body needs a run_id"}, 400)
                    return
                prompt = body.get("prompt")
                system = body.get("system")
                if prompt is not None and (not isinstance(prompt, str) or len(prompt) > 64 * 1024):
                    self._json({"error": "prompt must be a string up to 64 KiB"}, 400)
                    return
                if system is not None and (not isinstance(system, str) or len(system) > 64 * 1024):
                    self._json({"error": "system must be a string up to 64 KiB"}, 400)
                    return
                from . import playground as _playground
                from ._run import Budget as _Budget
                from .errors import JacklineError as _JacklineError

                budget = _Budget(usd=playground_budget_usd if playground_budget_usd is not None else 0.25, minutes=2)
                try:
                    source = journal_path if journal_path is not None else _journal.memory()
                    report = _playground.run(
                        agent,
                        body["run_id"].strip(),
                        journal=source,
                        prompt=prompt if prompt != "" else None,
                        system=system if system != "" else None,
                        model=model,
                        budget=budget,
                        out_journal=journal_path,
                    )
                except (_JacklineError, ValueError, TypeError) as exc:
                    self._json({"error": f"{type(exc).__name__}: {exc}"}, 400)
                    return
                except Exception as exc:
                    self._json({"error": f"{type(exc).__name__}: {exc}"}, 500)
                    return
                self._json(report, 200)
                return
            if parsed.path == "/api/datasets/run":
                if not self._same_origin():
                    self._json({"error": "cross-origin eval writes are not allowed"}, 403)
                    return
                if journal_path is None:
                    self._json({"error": "no journal configured"}, 503)
                    return
                try:
                    length = int(self.headers.get("content-length") or 0)
                except ValueError:
                    length = 0
                if length <= 0 or length > 64 * 1024:
                    self._json({"error": "body is too large or empty"}, 400)
                    return
                try:
                    body = json.loads(self.rfile.read(length).decode("utf-8"))
                except (UnicodeDecodeError, json.JSONDecodeError):
                    self._json({"error": "body must be JSON"}, 400)
                    return
                wanted = body.get("path") if isinstance(body, dict) else None
                available = _datasets(datasets)
                chosen = next(  # exact configured path only; never accept arbitrary filesystem paths
                    (d for d in available if d["path"] == wanted or str(Path(d["path"]).resolve()) == wanted),
                    None,
                )
                if chosen is None:
                    self._json({"error": "dataset is not configured in this server"}, 404)
                    return
                from . import evals as _evals

                try:
                    report = _evals.run_eval(chosen["cases"], journal=journal_path, name=chosen["name"])
                except Exception as exc:
                    self._json({"error": f"{type(exc).__name__}: {exc}"}, 400)
                    return
                self._json(report)
                return
            if parsed.path == "/api/datasets/promote":
                if not self._same_origin():
                    self._json({"error": "cross-origin dataset writes are not allowed"}, 403)
                    return
                if journal_path is None:
                    self._json({"error": "no journal configured"}, 503)
                    return
                try:
                    length = int(self.headers.get("content-length") or 0)
                except ValueError:
                    length = 0
                if length <= 0 or length > 64 * 1024:
                    self._json({"error": "body is too large or empty"}, 400)
                    return
                try:
                    body = json.loads(self.rfile.read(length).decode("utf-8"))
                except (UnicodeDecodeError, json.JSONDecodeError):
                    self._json({"error": "body must be JSON"}, 400)
                    return
                if not isinstance(body, dict):
                    self._json({"error": "body must be an object"}, 400)
                    return
                wanted = body.get("path")
                available = _datasets(datasets)
                chosen = next(  # exact configured path only; never accept arbitrary filesystem paths
                    (d for d in available if d["path"] == wanted or str(Path(d["path"]).resolve()) == wanted),
                    None,
                )
                if chosen is None:
                    self._json({"error": "dataset is not configured in this server"}, 404)
                    return
                run_id = body.get("run_id")
                if not isinstance(run_id, str) or not run_id.strip() or len(run_id) > 256:
                    self._json({"error": "promote needs a run_id"}, 400)
                    return
                run_id = run_id.strip()
                try:
                    _journal.entries(run_id, journal=journal_path)
                except Exception:
                    self._json({"error": f"run `{run_id}` is not in this journal"}, 404)
                    return
                case_id = body.get("id") or run_id
                if not isinstance(case_id, str) or not case_id.strip() or len(case_id) > 256:
                    self._json({"error": "case id must be a non-empty string up to 256 characters"}, 400)
                    return
                case_id = case_id.strip()
                expect = body.get("expect", {})
                if not isinstance(expect, dict):
                    self._json({"error": "case expect must be an object"}, 400)
                    return
                annotation = body.get("annotation")
                if annotation is not None and not isinstance(annotation, dict):
                    self._json({"error": "case annotation must be an object"}, 400)
                    return
                from . import evals as _evals

                try:
                    name, cases = _evals.load_cases(chosen["path"])
                except Exception as exc:
                    self._json({"error": f"{type(exc).__name__}: {exc}"}, 400)
                    return
                if any(str(case.get("id") or case.get("run_id")) == case_id for case in cases):
                    self._json({"error": f"dataset already has a case with id `{case_id}`"}, 409)
                    return
                case: dict[str, Any] = {"id": case_id, "run_id": run_id}
                if expect:
                    case["expect"] = expect
                if annotation is not None:
                    case["annotation"] = annotation
                metadata = None
                try:
                    existing = json.loads(Path(chosen["path"]).read_text(encoding="utf-8"))
                    if isinstance(existing, dict) and isinstance(existing.get("metadata"), dict):
                        metadata = existing["metadata"]
                except (OSError, json.JSONDecodeError):
                    pass
                try:
                    saved = _evals.save_dataset(
                        chosen["path"],
                        [*cases, case],
                        name=name,
                        metadata=metadata,
                    )
                except Exception as exc:
                    self._json({"error": f"{type(exc).__name__}: {exc}"}, 400)
                    return
                self._json(
                    {
                        "ok": True,
                        "path": chosen["path"],
                        "name": saved["name"],
                        "total": len(saved["cases"]),
                        "version": saved["version"],
                        "case": case,
                    }
                )
                return
            if parsed.path.startswith("/api/approvals/"):
                if not self._same_origin():
                    self._json({"error": "cross-origin approval writes are not allowed"}, 403)
                    return
                parts = parsed.path.removeprefix("/api/approvals/").strip("/").split("/")
                if len(parts) != 2 or parts[1] not in ("approve", "deny"):
                    self._json({"error": "not found"}, 404)
                    return
                approval_id = unquote(parts[0])
                if not approval_id or "/" in approval_id:
                    self._json({"error": "not found"}, 404)
                    return
                try:
                    length = int(self.headers.get("content-length") or 0)
                except ValueError:
                    length = 0
                if length < 0 or length > 64 * 1024:
                    self._json({"error": "approval body is too large"}, 400)
                    return
                body: Any = {}
                if length > 0:
                    try:
                        body = json.loads(self.rfile.read(length).decode("utf-8"))
                    except (UnicodeDecodeError, json.JSONDecodeError):
                        self._json({"error": "approval body must be JSON"}, 400)
                        return
                    if not isinstance(body, dict):
                        self._json({"error": "approval body must be an object"}, 400)
                        return
                self._gateway_proxy(
                    "POST",
                    f"/jackline/v1/admin/approvals/{quote(approval_id, safe='')}/{parts[1]}",
                    body,
                )
                return
            if parsed.path != "/api/annotations" and not parsed.path.startswith("/api/annotations/"):
                self._json({"error": "not found"}, 404)
                return
            if not self._same_origin():
                self._json({"error": "cross-origin annotation writes are not allowed"}, 403)
                return
            try:
                length = int(self.headers.get("content-length") or 0)
            except ValueError:
                length = 0
            if length <= 0 or length > 64 * 1024:
                self._json({"error": "annotation body is too large or empty"}, 400)
                return
            try:
                body = json.loads(self.rfile.read(length).decode("utf-8"))
            except (UnicodeDecodeError, json.JSONDecodeError):
                self._json({"error": "annotation body must be JSON"}, 400)
                return
            if not isinstance(body, dict):
                self._json({"error": "annotation body must be an object"}, 400)
                return
            path = annotations_path or _annotations.default_path(journal_path)
            if parsed.path.startswith("/api/annotations/"):
                suffix = parsed.path.removeprefix("/api/annotations/").strip("/")
                if suffix.endswith("/comment"):
                    ann_id = unquote(suffix.removesuffix("/comment").strip("/"))
                    try:
                        record = _annotations.comment(
                            path,
                            ann_id,
                            body.get("text") if "text" in body else body.get("body"),
                            author=body.get("author") or "local",
                        )
                    except ValueError as exc:
                        self._json({"error": str(exc)}, 400)
                        return
                    self._json(record, 201)
                    return
                if suffix.endswith("/adjudicate"):
                    ann_id = unquote(suffix.removesuffix("/adjudicate").strip("/"))
                    try:
                        record = _annotations.adjudicate(
                            path,
                            ann_id,
                            body.get("label", ""),
                            note=body.get("note", ""),
                            author=body.get("author") or "local",
                        )
                    except ValueError as exc:
                        self._json({"error": str(exc)}, 400)
                        return
                    self._json(record)
                    return
                ann_id = unquote(suffix)
                fields = {k: body[k] for k in ("status", "assignee", "note") if k in body}
                if not fields:
                    self._json({"error": "update needs status, assignee or note"}, 400)
                    return
                try:
                    record = _annotations.update(path, ann_id, actor=body.get("actor") or "local", **fields)
                except ValueError as exc:
                    self._json({"error": str(exc)}, 400)
                    return
                self._json(record)
                return
            try:
                record = _annotations.add(
                    path,
                    target=body.get("target") or ("span" if body.get("span_id") else "run"),
                    target_id=body.get("target_id") or body.get("span_id") or body.get("run_id") or "",
                    label=body.get("label", ""),
                    note=body.get("note", ""),
                    author=body.get("author", "local"),
                    run_id=body.get("run_id"),
                    span_id=body.get("span_id"),
                    trace_id=body.get("trace_id"),
                    tags=body.get("tags") if isinstance(body.get("tags"), list) else None,
                    assignee=body.get("assignee"),
                )
            except ValueError as exc:
                self._json({"error": str(exc)}, 400)
                return
            self._json(record, 201)

        def do_GET(self) -> None:
            if self._reject_bad_host():
                return
            parsed = urlparse(self.path)
            path = parsed.path
            if path in ("/", "/index.html"):
                self._send(200, UI_HTML.encode("utf-8"), "text/html; charset=utf-8")
                return
            if path == "/embed.js":
                self._send(200, EMBED_JS.encode("utf-8"), "application/javascript; charset=utf-8")
                return
            if path == "/api/health":
                self._json(
                    {
                        "ok": True,
                        "playground": agent is not None,
                        "journal": journal_path is not None,
                        "approvals": gateway_url is not None,
                        "online_evals": bool(online_evals),
                    }
                )
                return
            if path == "/api/approvals":
                if not gateway_url:
                    self._json({"configured": False, "pending": [], "recent": []})
                    return
                target = "/jackline/v1/admin/approvals"
                if parsed.query:
                    target += "?" + parsed.query
                self._gateway_proxy("GET", target)
                return
            if path.startswith("/api/approvals/"):
                approval_id = unquote(path.removeprefix("/api/approvals/").strip("/"))
                if not approval_id or "/" in approval_id:
                    self._json({"error": "not found"}, 404)
                    return
                self._gateway_proxy("GET", f"/jackline/v1/admin/approvals/{quote(approval_id, safe='')}")
                return
            if path == "/api/datasets":
                self._json({"datasets": _datasets(datasets)})
                return
            if path == "/api/traces":
                spans = _load_spans(traces_path)
                annotations, reports = _trace_metadata(
                    annotations_path or _annotations.default_path(journal_path), evals, spans
                )
                summaries = _trace_summaries(spans, annotations, reports)
                query_params = parse_qs(parsed.query)
                trace_id = query_params.get("trace_id", [None])[0]
                if trace_id:
                    items = [s for s in spans if s.get("trace_id") == trace_id]
                    items.sort(key=lambda s: (s.get("start_ms") or 0, s.get("end_ms") or 0))
                    self._json({"trace_id": trace_id, "spans": items})
                else:
                    matching = _filter_traces(summaries, spans, query_params)
                    self._json(
                        {
                            "traces": matching,
                            "spans": spans,
                            "total": len(summaries),
                            "matching": len(matching),
                        }
                    )
                return
            if path.startswith("/api/traces/"):
                trace_id = path.removeprefix("/api/traces/").strip("/")
                spans = _load_spans(traces_path)
                items = [s for s in spans if s.get("trace_id") == trace_id]
                items.sort(key=lambda s: (s.get("start_ms") or 0, s.get("end_ms") or 0))
                annotations, reports = _trace_metadata(
                    annotations_path or _annotations.default_path(journal_path), evals, spans
                )
                root = next((s for s in items if not s.get("parent_span_id")), items[0] if items else None)
                overlay = (
                    _trace_overlay(trace_id, root.get("run_id") if root else None, items, annotations, reports)
                    if items
                    else {}
                )
                self._json({"trace_id": trace_id, "spans": items, **overlay})
                return
            if path == "/api/diff":
                query = parse_qs(parsed.query)
                left_id = query.get("left", [None])[0]
                right_id = query.get("right", [None])[0]
                if not left_id or not right_id:
                    self._json({"error": "diff needs left and right trace ids"}, 400)
                    return
                spans = _load_spans(traces_path)
                left_spans = sorted(
                    (s for s in spans if s.get("trace_id") == left_id),
                    key=lambda s: (s.get("start_ms") or 0, s.get("end_ms") or 0),
                )
                right_spans = sorted(
                    (s for s in spans if s.get("trace_id") == right_id),
                    key=lambda s: (s.get("start_ms") or 0, s.get("end_ms") or 0),
                )
                if not left_spans or not right_spans:
                    self._json({"error": "trace not found"}, 404)
                    return
                result = _diff_traces(left_spans, right_spans)
                result["left_trace_id"] = left_id
                result["right_trace_id"] = right_id
                self._json(result)
                return
            if path == "/api/annotations/agreement":
                self._json(_annotations.agreement(annotations_path or _annotations.default_path(journal_path)))
                return
            if path == "/api/annotations":
                query = parse_qs(parsed.query)
                rows = _annotations.all(
                    annotations_path or _annotations.default_path(journal_path),
                    run_id=query.get("run_id", [None])[0],
                    span_id=query.get("span_id", [None])[0],
                    trace_id=query.get("trace_id", [None])[0],
                    label=query.get("label", [None])[0],
                    author=query.get("author", [None])[0],
                    tag=query.get("tag", [None])[0],
                    status=query.get("status", [None])[0],
                    assignee=query.get("assignee", [None])[0],
                )
                self._json({"annotations": rows})
                return
            if path == "/api/evals":
                self._json({"reports": _eval_reports(evals)})
                return
            if path == "/api/online-evals":
                self._json(_online_evals(online_evals))
                return
            if path.startswith("/api/postmortem/"):
                run_id = unquote(path.removeprefix("/api/postmortem/").strip("/"))
                if journal_path is None:
                    self._json({"error": "no journal configured"}, 404)
                    return
                try:
                    report = _postmortem.report(
                        run_id,
                        journal=journal_path,
                        traces=traces_path,
                        annotations=annotations_path or _annotations.default_path(journal_path),
                    )
                except Exception as exc:
                    self._json({"error": str(exc)}, 404)
                    return
                self._json(report)
                return
            if path == "/api/journal/runs":
                self._json({"runs": _journal_runs(journal_path)})
                return
            if path.startswith("/api/journal/runs/"):
                run_id = path.removeprefix("/api/journal/runs/").strip("/")
                try:
                    self._json({"run_id": run_id, "entries": _journal_entries(journal_path, run_id)})
                except Exception as exc:
                    self._json({"error": str(exc)}, 404)
                return
            self._json({"error": "not found"}, 404)

    return Handler


class _Server(ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def create_server(
    journal: str | Path | None = None,
    traces: str | Path | None = None,
    host: str = "127.0.0.1",
    port: int = 8011,
    annotations: str | Path | None = None,
    evals: Any = None,
    online_evals: Any = None,
    agent: Any = None,
    model: Any = None,
    playground_budget_usd: float | None = None,
    datasets: Any = None,
    gateway_url: str | None = None,
    admin_key_env: str = "JACKLINE_ADMIN_KEY",
) -> ThreadingHTTPServer:
    """Bind a local devtools server (use port=0 to pick an ephemeral port)."""
    if host not in ("127.0.0.1", "localhost", "::1"):
        raise ValueError("the Jackline devtools server only binds to loopback")
    gateway_url = _normalize_gateway_url(gateway_url)
    return _Server(
        (host, port),
        _handler(
            journal,
            traces,
            annotations,
            evals,
            online_evals,
            agent,
            model,
            playground_budget_usd,
            datasets,
            gateway_url,
            admin_key_env,
        ),
    )


DEFAULT_PORT = 8011
PORT_SPAN = 90


def _registry_path() -> Path:
    value = os.environ.get("JACKLINE_DEVTOOLS_REGISTRY")
    if value:
        return Path(value)
    return Path.home() / ".jackline" / "devtools.json"


def _registry_lock():
    return file_lock(_registry_path().with_suffix(".lock"))


def _empty_registry() -> dict[str, Any]:
    return {"servers": [], "last_ports": {}}


def _read_registry() -> dict[str, Any]:
    path = _registry_path()
    if not path.is_file():
        return _empty_registry()
    try:
        data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        return _empty_registry()
    if not isinstance(data, dict):
        return _empty_registry()
    servers = data.get("servers")
    last_ports = data.get("last_ports")
    return {
        "servers": servers if isinstance(servers, list) else [],
        "last_ports": last_ports if isinstance(last_ports, dict) else {},
    }


def _write_registry(data: dict[str, Any]) -> None:
    path = _registry_path()
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(f"{path.name}.{os.getpid()}.tmp")
    tmp.write_text(json.dumps(data, indent=2, ensure_ascii=False), encoding="utf-8")
    os.replace(tmp, path)


def _pid_alive(pid: int) -> bool:
    if pid <= 0:
        return False
    if os.name == "nt":
        import ctypes

        kernel32 = ctypes.windll.kernel32
        handle = kernel32.OpenProcess(0x1000, False, pid)
        if not handle:
            return False
        kernel32.CloseHandle(handle)
        return True
    try:
        os.kill(pid, 0)
        return True
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    except OSError:
        return False


def _healthy(host: str, port: int) -> bool:
    try:
        with urlopen(f"http://{host}:{port}/api/health", timeout=0.4) as resp:
            data = json.loads(resp.read().decode())
            return bool(data.get("ok"))
    except Exception:
        return False


def _prune_servers(entries: list[Any]) -> list[dict[str, Any]]:
    active = []
    for entry in entries:
        if not isinstance(entry, dict):
            continue
        pid = entry.get("pid")
        host = entry.get("host") or "127.0.0.1"
        port = entry.get("port")
        if not isinstance(pid, int) or not isinstance(port, int):
            continue
        if _pid_alive(pid) and _healthy(str(host), port):
            active.append(entry)
    return active


def _project_key(project: str | None, journal: str | Path | None, traces: str | Path | None) -> tuple[str, str, str]:
    label = (project or Path.cwd().name or "default").strip()
    j = str(Path(journal).resolve()) if journal is not None else ""
    t = (
        str(Path(traces).resolve())
        if traces is not None
        else str(Path(os.environ.get("JACKLINE_TRACE_FILE", "")).resolve())
        if os.environ.get("JACKLINE_TRACE_FILE")
        else ""
    )
    return label, j, t


def _key_string(key: tuple[str, str, str]) -> str:
    return "|".join(key)


def _port_free(host: str, port: int) -> bool:
    bind_host = "127.0.0.1" if host == "localhost" else host
    # A live listener answers; this also detects reusable sockets on Windows
    # where SO_REUSEADDR can let a second bind succeed.
    try:
        with socket.create_connection((bind_host, port), timeout=0.15):
            return False
    except OSError:
        pass
    family = socket.AF_INET6 if ":" in bind_host else socket.AF_INET
    with socket.socket(family, socket.SOCK_STREAM) as sock:
        if os.name != "nt":
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        try:
            sock.bind((bind_host, port))
        except OSError:
            return False
    return True


def _choose_port(
    host: str,
    explicit: int | None,
    preferred: int,
    active_ports: set[int],
) -> int:
    if explicit is not None:
        if not _port_free(host, explicit):
            raise OSError(f"port {explicit} is already in use on {host}")
        return explicit
    candidates = []
    for offset in range(PORT_SPAN):
        port = DEFAULT_PORT + ((preferred - DEFAULT_PORT + offset) % PORT_SPAN)
        if port not in active_ports:
            candidates.append(port)
    # Also try the preferred port if it was stored outside the default span.
    if preferred not in candidates and preferred not in active_ports:
        candidates.insert(0, preferred)
    for port in candidates:
        if _port_free(host, port):
            return port
    raise OSError("no free loopback port for the Jackline devtools server")


def start_devtools_server(
    journal: str | Path | None = None,
    traces: str | Path | None = None,
    host: str = "127.0.0.1",
    port: int | None = None,
    project: str | None = None,
    reuse: bool = True,
    annotations: str | Path | None = None,
    evals: Any = None,
    online_evals: Any = None,
    agent: Any = None,
    model: Any = None,
    agent_spec: str | None = None,
    model_spec: str | None = None,
    playground_budget_usd: float | None = None,
    datasets: Any = None,
    gateway_url: str | None = None,
    admin_key_env: str = "JACKLINE_ADMIN_KEY",
) -> tuple[ThreadingHTTPServer | None, dict[str, Any], bool]:
    """Start or reuse a devtools server and record it in the local registry.

    Returns ``(server, entry, reused)``. If an active server for the same
    project/journal/traces exists, ``server`` is ``None`` and ``entry`` is the
    existing server's registry entry.
    """
    key = _project_key(project, journal, traces)
    key_str = _key_string(key)
    gateway_url = _normalize_gateway_url(gateway_url)
    host = "127.0.0.1" if host == "localhost" else host
    annotation_path = str(Path(annotations).resolve() if annotations else _annotations.default_path(journal).resolve())
    eval_paths = [
        str(Path(raw).resolve()) for raw in ([evals] if isinstance(evals, (str, Path)) else list(evals or []))
    ]
    dataset_paths = [
        str(Path(raw).resolve()) for raw in ([datasets] if isinstance(datasets, (str, Path)) else list(datasets or []))
    ]
    online_eval_paths = [
        str(Path(raw).resolve())
        for raw in ([online_evals] if isinstance(online_evals, (str, Path)) else list(online_evals or []))
    ]
    with _registry_lock():
        registry = _read_registry()
        active = _prune_servers(registry.get("servers", []))
        if reuse:
            for entry in active:
                if (
                    entry.get("key") == key_str
                    and entry.get("host") == host
                    and entry.get("annotations", annotation_path) == annotation_path
                    and entry.get("evals", []) == eval_paths
                    and entry.get("online_evals", []) == online_eval_paths
                    and entry.get("datasets", []) == dataset_paths
                    and entry.get("agent") == agent_spec
                    and entry.get("model") == model_spec
                    and entry.get("playground_budget_usd") == playground_budget_usd
                    and entry.get("gateway_url") == gateway_url
                    and entry.get("admin_key_env") == admin_key_env
                    and (port is None or entry.get("port") == port)
                    and _healthy(str(entry.get("host")), int(entry.get("port")))
                ):
                    registry["servers"] = active
                    _write_registry(registry)
                    return None, entry, True
        active_ports = {int(e["port"]) for e in active if isinstance(e.get("port"), int)}
        preferred = registry.get("last_ports", {}).get(key_str, DEFAULT_PORT)
        if not isinstance(preferred, int):
            preferred = DEFAULT_PORT
        chosen = _choose_port(host, port, preferred, active_ports)
        server = create_server(
            journal=journal,
            traces=traces,
            host=host,
            port=chosen,
            annotations=annotation_path,
            evals=eval_paths,
            online_evals=online_eval_paths,
            agent=agent,
            model=model,
            playground_budget_usd=playground_budget_usd,
            datasets=dataset_paths,
            gateway_url=gateway_url,
            admin_key_env=admin_key_env,
        )
        entry = {
            "key": key_str,
            "project": key[0],
            "pid": os.getpid(),
            "host": host,
            "port": chosen,
            "journal": key[1],
            "traces": key[2],
            "annotations": annotation_path,
            "evals": eval_paths,
            "online_evals": online_eval_paths,
            "datasets": dataset_paths,
            "agent": agent_spec,
            "model": model_spec,
            "playground_budget_usd": playground_budget_usd,
            "gateway_url": gateway_url,
            "admin_key_env": admin_key_env,
            "url": f"http://{host}:{chosen}/",
            "started_at": int(time.time() * 1000),
        }
        active.append(entry)
        registry["servers"] = active
        registry.setdefault("last_ports", {})[key_str] = chosen
        _write_registry(registry)
        return server, entry, False


def unregister_devtools_server(entry: dict[str, Any]) -> None:
    with _registry_lock():
        registry = _read_registry()
        active = [
            e
            for e in _prune_servers(registry.get("servers", []))
            if not (
                e.get("pid") == entry.get("pid")
                and e.get("port") == entry.get("port")
                and e.get("key") == entry.get("key")
            )
        ]
        registry["servers"] = active
        _write_registry(registry)


def list_devtools_servers() -> list[dict[str, Any]]:
    with _registry_lock():
        registry = _read_registry()
        active = _prune_servers(registry.get("servers", []))
        registry["servers"] = active
        _write_registry(registry)
        return active


def stop_devtools_server(
    project: str | None = None,
    journal: str | Path | None = None,
    traces: str | Path | None = None,
    port: int | None = None,
) -> list[dict[str, Any]]:
    key_str = _key_string(_project_key(project, journal, traces))
    stopped = []
    with _registry_lock():
        registry = _read_registry()
        active = _prune_servers(registry.get("servers", []))
        remaining = []
        for entry in active:
            match = entry.get("key") == key_str or (port is not None and entry.get("port") == port)
            if not match:
                remaining.append(entry)
                continue
            pid = entry.get("pid")
            if isinstance(pid, int) and pid != os.getpid():
                try:
                    os.kill(pid, signal.SIGTERM)
                except OSError:
                    pass
            stopped.append(entry)
        registry["servers"] = remaining
        _write_registry(registry)
    return stopped


def serve(
    journal: str | Path | None = None,
    traces: str | Path | None = None,
    host: str = "127.0.0.1",
    port: int | None = None,
    project: str | None = None,
    annotations: str | Path | None = None,
    evals: Any = None,
    online_evals: Any = None,
    agent: Any = None,
    model: Any = None,
    agent_spec: str | None = None,
    model_spec: str | None = None,
    playground_budget_usd: float | None = None,
    datasets: Any = None,
    gateway_url: str | None = None,
    admin_key_env: str = "JACKLINE_ADMIN_KEY",
) -> None:
    server, entry, reused = start_devtools_server(
        journal=journal,
        traces=traces,
        host=host,
        port=port,
        project=project,
        annotations=annotations,
        evals=evals,
        online_evals=online_evals,
        agent=agent,
        model=model,
        agent_spec=agent_spec,
        model_spec=model_spec,
        playground_budget_usd=playground_budget_usd,
        datasets=datasets,
        gateway_url=gateway_url,
        admin_key_env=admin_key_env,
    )
    if reused or server is None:
        print(f"Jackline devtools already running for {entry.get('project')}: {entry.get('url')}")
        return
    print(f"Jackline devtools for {entry.get('project')}: {entry.get('url')}")
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        unregister_devtools_server(entry)


EMBED_JS = (Path(__file__).resolve().parent / "devtools_embed.js").read_text(encoding="utf-8")
UI_HTML = (Path(__file__).resolve().parent / "devtools_ui.html").read_text(encoding="utf-8")
