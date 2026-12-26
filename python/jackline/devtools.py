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


EMBED_JS = r"""
(() => {
  function devtoolsSrc(el) {
    const src = el.getAttribute("src");
    if (src) return src;
    const port = el.getAttribute("port") || "8011";
    return "http://127.0.0.1:" + port + "/";
  }

  class JacklineDevtools extends HTMLElement {
    connectedCallback() {
      const iframe = document.createElement("iframe");
      iframe.src = devtoolsSrc(this);
      iframe.title = this.getAttribute("title") || "Jackline DevTools";
      iframe.style.cssText = "width:100%;height:100%;border:0;border-radius:8px;background:#0b1220";
      iframe.setAttribute("allow", "clipboard-write");
      this.style.display = "block";
      this.replaceChildren(iframe);
    }
  }

  const DRAWER_CSS = `
    :host { font-family: ui-sans-serif, system-ui, -apple-system, Segoe UI, sans-serif; }
    .jl-toggle { position:fixed; bottom:16px; right:16px; z-index:2147483001; border:1px solid #334155;
      background:#1d4ed8; color:#fff; border-radius:999px; padding:8px 14px; font:600 13px/1 ui-sans-serif,system-ui,sans-serif;
      cursor:pointer; box-shadow:0 8px 24px rgba(0,0,0,.35); }
    .jl-toggle:hover { background:#2563eb; }
    .jl-toggle:focus-visible, .jl-close:focus-visible { outline:2px solid #93c5fd; outline-offset:2px; }
    .jl-panel { position:fixed; top:0; bottom:0; right:0; width:520px; max-width:94vw; z-index:2147483000;
      display:flex; flex-direction:column; background:#0b1220; color:#e5e7eb;
      box-shadow:0 0 0 1px #1f2937, -8px 0 30px rgba(0,0,0,.35); }
    .jl-panel[hidden] { display:none; }
    .jl-head { display:flex; align-items:center; justify-content:space-between; gap:10px; padding:8px 12px;
      border-bottom:1px solid #1f2937; background:#111827; font-size:13px; }
    .jl-title { font-weight:650; }
    .jl-close { border:0; background:#1f2937; color:#e5e7eb; border-radius:6px; padding:4px 9px; cursor:pointer; font-size:14px; }
    .jl-body { flex:1; min-height:0; }
    .jl-body iframe { width:100%; height:100%; border:0; background:#0b1220; }
  `;

  class JacklineDevtoolsDrawer extends HTMLElement {
    static get observedAttributes() { return ["open", "side", "port", "src", "title", "label", "width"]; }
    constructor() {
      super();
      this.attachShadow({ mode: "open" });
      this._open = false;
      this._frame = null;
      this._onKey = (event) => { if (event.key === "Escape" && this._open) this.close(); };
    }
    connectedCallback() {
      this._render();
      window.addEventListener("keydown", this._onKey);
      if (this.hasAttribute("open")) this.open();
      else this._update();
    }
    disconnectedCallback() {
      window.removeEventListener("keydown", this._onKey);
      this._open = false;
      this._renderFrame();
    }
    attributeChangedCallback(name, oldValue, newValue) {
      if (oldValue === newValue || !this._panel) return;
      if (name === "open") {
        if (newValue !== null) this.open();
        else this.close();
        return;
      }
      if (name === "port" || name === "src") {
        if (this._frame) this._frame.src = devtoolsSrc(this);
      }
      this._update();
    }
    get open() { return this._open; }
    set open(value) { if (value) this.open(); else this.close(); }
    open() {
      if (this._open) return;
      this._open = true;
      if (this.getAttribute("open") === null) this.setAttribute("open", "");
      this._renderFrame();
      this._update();
      this.dispatchEvent(new CustomEvent("jackline-open", { bubbles: true, composed: true }));
    }
    close() {
      if (!this._open) return;
      this._open = false;
      if (this.getAttribute("open") !== null) this.removeAttribute("open");
      this._renderFrame();
      this._update();
      this.dispatchEvent(new CustomEvent("jackline-close", { bubbles: true, composed: true }));
    }
    toggle() { if (this._open) this.close(); else this.open(); }
    _render() {
      const style = document.createElement("style");
      style.textContent = DRAWER_CSS;
      const toggle = document.createElement("button");
      toggle.type = "button";
      toggle.className = "jl-toggle";
      toggle.setAttribute("part", "toggle");
      toggle.addEventListener("click", () => this.toggle());
      const panel = document.createElement("aside");
      panel.className = "jl-panel";
      panel.setAttribute("part", "panel");
      panel.setAttribute("role", "dialog");
      panel.setAttribute("aria-modal", "false");
      const head = document.createElement("div");
      head.className = "jl-head";
      const title = document.createElement("strong");
      title.className = "jl-title";
      const close = document.createElement("button");
      close.type = "button";
      close.className = "jl-close";
      close.setAttribute("aria-label", "Close Jackline DevTools");
      close.setAttribute("part", "close");
      close.textContent = "×";
      close.addEventListener("click", () => this.close());
      head.append(title, close);
      const body = document.createElement("div");
      body.className = "jl-body";
      panel.append(head, body);
      this.shadowRoot.replaceChildren(style, toggle, panel);
      this._toggle = toggle;
      this._panel = panel;
      this._title = title;
      this._body = body;
      this._renderFrame();
      this._update();
    }
    _renderFrame() {
      if (!this._body) return;
      if (this._open) {
        if (!this._frame) {
          const iframe = document.createElement("iframe");
          iframe.src = devtoolsSrc(this);
          iframe.title = this.getAttribute("title") || "Jackline DevTools";
          iframe.setAttribute("allow", "clipboard-write");
          this._body.replaceChildren(iframe);
          this._frame = iframe;
        }
      } else {
        this._body.replaceChildren();
        this._frame = null;
      }
    }
    _update() {
      if (!this._panel) return;
      const side = this.getAttribute("side") === "left" ? "left" : "right";
      const width = this.getAttribute("width") || "520px";
      const label = this.getAttribute("label") || "Jackline";
      const title = this.getAttribute("title") || "Jackline DevTools";
      this._panel.style.width = width;
      this._panel.style.left = side === "left" ? "0" : "auto";
      this._panel.style.right = side === "right" ? "0" : "auto";
      this._panel.hidden = !this._open;
      this._panel.setAttribute("aria-label", title);
      this._title.textContent = title;
      this._toggle.textContent = label;
      this._toggle.style.left = side === "left" ? "16px" : "auto";
      this._toggle.style.right = side === "right" ? "16px" : "auto";
      this._toggle.setAttribute("aria-expanded", String(this._open));
      this._toggle.setAttribute("aria-label", (this._open ? "Close " : "Open ") + title);
      if (this._frame) this._frame.title = title;
    }
  }

  if (!customElements.get("jackline-devtools")) {
    customElements.define("jackline-devtools", JacklineDevtools);
  }
  if (!customElements.get("jackline-devtools-drawer")) {
    customElements.define("jackline-devtools-drawer", JacklineDevtoolsDrawer);
  }
  function findDrawer(target) {
    if (target && typeof target === "object" && typeof target.open === "function") return target;
    if (typeof target === "string") return document.querySelector(target);
    return document.querySelector("jackline-devtools-drawer");
  }
  const api = window.JacklineDevtools || {};
  api.open = (target) => { const el = findDrawer(target); if (el) el.open(); return el; };
  api.close = (target) => { const el = findDrawer(target); if (el) el.close(); return el; };
  api.toggle = (target) => { const el = findDrawer(target); if (el) el.toggle(); return el; };
  api.mount = (options) => {
    const opts = options || {};
    const el = document.createElement("jackline-devtools-drawer");
    for (const key of ["port", "src", "side", "width", "title", "label"]) {
      if (opts[key] !== undefined && opts[key] !== null) el.setAttribute(key, String(opts[key]));
    }
    document.body.appendChild(el);
    if (opts.open === true) el.open();
    return el;
  };
  window.JacklineDevtools = api;
})();
"""
UI_HTML = r"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>Jackline DevTools</title>
<style>
:root { color-scheme: dark; --bg:#0b1220; --panel:#111827; --line:#1f2937; --text:#e5e7eb; --muted:#94a3b8; --accent:#60a5fa; --ok:#34d399; --bad:#f87171; --warn:#fbbf24; }
* { box-sizing:border-box; }
body { margin:0; background:var(--bg); color:var(--text); font:13px/1.45 ui-sans-serif,system-ui,-apple-system,Segoe UI,sans-serif; }
header { display:flex; align-items:center; gap:12px; padding:10px 14px; border-bottom:1px solid var(--line); background:var(--panel); }
header h1 { font-size:14px; margin:0; font-weight:650; }
header .badge { font-size:11px; color:var(--muted); border:1px solid var(--line); border-radius:999px; padding:2px 8px; }
button { background:#1d4ed8; color:#fff; border:0; border-radius:6px; padding:5px 10px; cursor:pointer; }
button.secondary { background:#1f2937; color:var(--text); }
main { display:grid; grid-template-columns:minmax(240px, 320px) 1fr; min-height:calc(100vh - 45px); }
#sidebar { border-right:1px solid var(--line); overflow:auto; max-height:calc(100vh - 45px); }
.item { padding:8px 12px; border-bottom:1px solid var(--line); cursor:pointer; }
.item:hover, .item.active { background:#172033; }
.item .title { font-weight:600; white-space:nowrap; overflow:hidden; text-overflow:ellipsis; }
.item .meta { color:var(--muted); font-size:11px; display:flex; gap:8px; margin-top:2px; }
.badge-ok { color:var(--ok); } .badge-bad { color:var(--bad); } .badge-warn { color:var(--warn); }
#content { padding:12px; overflow:auto; max-height:calc(100vh - 45px); }
.toolbar { display:flex; gap:8px; align-items:center; margin-bottom:10px; flex-wrap:wrap; }
.card { background:var(--panel); border:1px solid var(--line); border-radius:8px; margin-bottom:10px; }
.card-head { padding:7px 10px; border-bottom:1px solid var(--line); font-weight:600; display:flex; justify-content:space-between; gap:10px; }
.spans { padding:8px 10px; }
.span-row { display:grid; grid-template-columns: 1fr 90px 110px; gap:8px; align-items:center; padding:5px 4px; border-radius:5px; cursor:pointer; border:1px solid transparent; }
.span-row:hover { background:#172033; }
.span-row.active { background:#172033; border-color:#2563eb; }
.span-name { white-space:nowrap; overflow:hidden; text-overflow:ellipsis; }
.kind { display:inline-block; min-width:58px; font-size:10px; color:#cbd5f5; background:#1d2b46; border-radius:4px; padding:1px 5px; margin-right:6px; text-align:center; }
.waterfall { height:10px; background:#0f172a; position:relative; border-radius:3px; overflow:hidden; }
.waterfall > i { position:absolute; top:0; bottom:0; background:var(--accent); border-radius:3px; opacity:.8; }
pre { margin:0; padding:10px; background:#0a0f1a; border-radius:6px; overflow:auto; max-height:230px; font-size:11px; }
.detail-grid { display:grid; grid-template-columns:1fr 1fr; gap:10px; }
.kv { color:var(--muted); font-size:11px; margin-bottom:2px; }
.pill { border:1px solid var(--line); border-radius:999px; padding:1px 7px; font-size:10px; }
.error-text { color:var(--bad); }
.bubble { padding:7px 9px; border-radius:7px; margin:6px 0; border:1px solid var(--line); background:#0f172a; }
.bubble.user { border-left:3px solid #34d399; }
.bubble.assistant { border-left:3px solid #818cf8; }
.bubble.system { border-left:3px solid #fbbf24; }
.bubble.tool { border-left:3px solid #60a5fa; }
.bubble.other { border-left:3px solid #64748b; }
.bubble .role { display:block; font-size:10px; letter-spacing:.04em; text-transform:uppercase; color:var(--muted); margin-bottom:4px; }
.bubble pre { background:#0a0f1a; max-height:260px; }
.empty { color:var(--muted); padding:20px; text-align:center; }
@media (max-width:720px) { main { grid-template-columns:1fr; } #sidebar { max-height:32vh; border-right:0; border-bottom:1px solid var(--line); } #content { max-height:none; } .detail-grid { grid-template-columns:1fr; } }
</style>
</head>
<body>
<header>
  <h1>Jackline DevTools</h1>
  <span class="badge" id="mode">traces</span>
  <button class="secondary" id="tabTraces">Traces</button>
  <button class="secondary" id="tabRuns">Journal runs</button>
  <button class="secondary" id="tabDialogue">Dialogue</button>
  <button class="secondary" id="tabEvals">Evals</button>
  <button class="secondary" id="tabOnlineEvals">Online evals</button>
  <button class="secondary" id="tabDatasets">Datasets</button>
  <button class="secondary" id="tabApprovals">Approvals</button>
  <button class="secondary" id="tabCompare">Compare</button>
  <input id="search" placeholder="Search…" style="background:#0b1220;color:var(--text);border:1px solid var(--line);border-radius:6px;padding:4px 8px;width:170px">
  <select id="traceFilter" style="background:#0b1220;color:var(--text);border:1px solid var(--line);border-radius:6px;padding:4px 6px">
    <option value="all">All traces</option>
    <option value="error">Errors</option>
    <option value="annotated">Annotated</option>
    <option value="eval-fail">Eval failed</option>
    <option value="eval-pass">Eval passed</option>
  </select>
  <label class="kv" style="display:flex;align-items:center;gap:4px"><input type="checkbox" id="live"> Live</label>
  <span style="flex:1"></span>
  <button id="refresh">Refresh</button>
</header>
<main>
  <aside id="sidebar"></aside>
  <section id="content"><div class="empty">Select a trace or run.</div></section>
</main>
<script>
const $ = (id) => document.getElementById(id);
let tab = "traces";
let traces = [];
let selectedTrace = null;
let selectedSpan = null;
let runs = [];
let evalReports = [];
let selectedReport = null;
let onlineEvalsData = {rules: [], records: [], total: 0};
let datasets = [];
let selectedDataset = null;
let datasetReport = null;
let approvalsData = {configured: false, pending: [], recent: [], required_approvals: 1};
let selectedApproval = null;
let selectedDialogue = null;
let searchQuery = "";
let traceFilter = "all";
let compareLeft = null;
let compareRight = null;
let liveTimer = null;

function traceQuery() {
  if (traceFilter === "error") return "?status=error";
  if (traceFilter === "annotated") return "?annotated=1";
  if (traceFilter === "eval-fail") return "?eval=fail";
  if (traceFilter === "eval-pass") return "?eval=pass";
  return "";
}

async function getJSON(url) {
  const r = await fetch(url, {cache:"no-store"});
  if (!r.ok) throw new Error(await r.text());
  return r.json();
}
function esc(v) {
  return String(v ?? "").replace(/[&<>"']/g, (c) => ({"&":"&amp;","<":"&lt;",">":"&gt;",'"':"&quot;","'":"&#39;"}[c]));
}
function fmtMs(ms) { return ms == null ? "—" : `${Math.round(ms)} ms`; }
function fmtTime(ms) { return ms ? new Date(ms).toLocaleTimeString() : "—"; }
function kindColor(kind) { return kind === "LLM" ? "#818cf8" : kind === "TOOL" ? "#34d399" : kind === "RETRIEVER" ? "#fbbf24" : "#60a5fa"; }

function matchesSearch(...values) {
  if (!searchQuery) return true;
  const hay = values.map(v => String(v ?? "").toLowerCase()).join(" ");
  return hay.includes(searchQuery);
}

async function refresh() {
  if (tab === "dialogue") {
    const data = await getJSON("/api/traces" + traceQuery());
    traces = data.traces || [];
    $("mode").textContent = `${traces.length} trace${traces.length === 1 ? "" : "s"}`;
    if (selectedDialogue && !traces.find(t => t.trace_id === selectedDialogue)) selectedDialogue = null;
    if (!selectedDialogue && traces.length) selectedDialogue = traces[0].trace_id;
    renderSidebar();
    if (selectedDialogue) await loadDialogue(selectedDialogue);
    else $("content").innerHTML = `<div class="empty">No traces recorded yet. Enable jl.telemetry.configure(...) or set JACKLINE_TRACE_FILE.</div>`;
    return;
  }
  if (tab === "compare") {
    const data = await getJSON("/api/traces" + traceQuery());
    traces = data.traces || [];
    $("mode").textContent = `${traces.length} trace${traces.length === 1 ? "" : "s"}`;
    if (compareLeft && !traces.find(t => t.trace_id === compareLeft)) compareLeft = null;
    if (compareRight && !traces.find(t => t.trace_id === compareRight)) compareRight = null;
    if (!compareLeft && traces.length) compareLeft = traces[0].trace_id;
    if (!compareRight && traces.length > 1) compareRight = traces[1].trace_id;
    else if (!compareRight && traces.length) compareRight = traces[0].trace_id;
    renderSidebar();
    renderCompareView();
    return;
  }
  if (tab === "approvals") {
    let data = {configured: false, pending: [], recent: [], required_approvals: 1};
    try { data = await getJSON("/api/approvals"); } catch (err) { data = {configured: true, error: String(err.message || err), pending: [], recent: []}; }
    approvalsData = data;
    $("mode").textContent = `${(data.pending || []).length} pending approval${(data.pending || []).length === 1 ? "" : "s"}`;
    const all = (data.pending || []).concat(data.recent || []);
    if (selectedApproval && !all.find(a => a.id === selectedApproval)) selectedApproval = null;
    if (!selectedApproval && (data.pending || []).length) selectedApproval = data.pending[0].id;
    renderSidebar();
    renderApprovals();
    return;
  }
  if (tab === "datasets") {
    const data = await getJSON("/api/datasets");
    datasets = data.datasets || [];
    $("mode").textContent = `${datasets.length} dataset${datasets.length === 1 ? "" : "s"}`;
    if (selectedDataset && !datasets.find(d => d.path === selectedDataset)) selectedDataset = null;
    if (!selectedDataset && datasets.length) selectedDataset = datasets[0].path;
    renderSidebar();
    renderDataset();
    return;
  }
  if (tab === "evals") {
    const data = await getJSON("/api/evals");
    evalReports = data.reports || [];
    $("mode").textContent = `${evalReports.length} report${evalReports.length === 1 ? "" : "s"}`;
    if (selectedReport && !evalReports.find(r => r.path === selectedReport)) selectedReport = null;
    if (!selectedReport && evalReports.length) selectedReport = evalReports[0].path;
    renderSidebar();
    if (selectedReport) renderEvalReport(evalReports.find(r => r.path === selectedReport));
    else $("content").innerHTML = `<div class="empty">No eval reports. Run <code>jackline eval cases.json --out report.json</code> and start <code>jackline ui --eval-report report.json</code>.</div>`;
    return;
  }
  if (tab === "online-evals") {
    onlineEvalsData = await getJSON("/api/online-evals");
    const n = onlineEvalsData.total || 0;
    $("mode").textContent = `${n} online eval${n === 1 ? "" : "s"}`;
    renderSidebar();
    renderOnlineEvals();
    return;
  }
  if (tab === "traces") {
    const data = await getJSON("/api/traces" + traceQuery());
    traces = data.traces || [];
    $("mode").textContent = `${traces.length} trace${traces.length === 1 ? "" : "s"}`;
    renderSidebar();
    if (selectedTrace && !traces.find(t => t.trace_id === selectedTrace)) selectedTrace = null;
    if (!selectedTrace && traces.length) selectedTrace = traces[0].trace_id;
    if (selectedTrace) await loadTrace(selectedTrace); else $("content").innerHTML = `<div class="empty">No traces recorded yet. Enable jl.telemetry.configure(...) or set JACKLINE_TRACE_FILE.</div>`;
  } else {
    const data = await getJSON("/api/journal/runs");
    runs = data.runs || [];
    $("mode").textContent = `${runs.length} run${runs.length === 1 ? "" : "s"}`;
    renderSidebar();
    if (!selectedTrace && runs.length) selectedTrace = runs[0].run_id;
    if (selectedTrace) await loadRun(selectedTrace);
  }
}

function renderSidebar() {
  const el = $("sidebar");
  if (tab === "dialogue") {
    const visible = traces.filter(t => matchesSearch(t.name, t.run_id, t.trace_id, (t.kinds||[]).join(" ")));
    if (!visible.length) { el.innerHTML = `<div class="empty">No traces</div>`; return; }
    el.innerHTML = visible.map(t => `<div class="item ${t.trace_id===selectedDialogue?"active":""}" data-id="${esc(t.trace_id)}">
      <div class="title">${esc(t.name)}</div>
      <div class="meta"><span class="${t.has_error?"badge-bad":"badge-ok"}">${t.has_error?"error":"ok"}</span><span>${t.span_count} spans</span><span>${esc(t.run_id||"")}</span></div>
    </div>`).join("");
    el.querySelectorAll(".item").forEach(node => node.onclick = () => { selectedDialogue = node.dataset.id; renderSidebar(); loadDialogue(selectedDialogue); });
    return;
  }
  if (tab === "compare") {
    const visible = traces.filter(t => matchesSearch(t.name, t.run_id, t.trace_id));
    if (!visible.length) { el.innerHTML = `<div class="empty">No traces</div>`; return; }
    el.innerHTML = visible.map(t => `<div class="item ${t.trace_id===compareLeft?"active":""}" data-id="${esc(t.trace_id)}">
      <div class="title">${esc(t.name)}</div>
      <div class="meta"><span class="${t.has_error?"badge-bad":"badge-ok"}">${t.has_error?"error":"ok"}</span><span>${t.span_count} spans</span><span>${esc(t.run_id||"")}</span></div>
    </div>`).join("");
    el.querySelectorAll(".item").forEach(node => node.onclick = () => { compareLeft = node.dataset.id; renderSidebar(); renderCompareView(); });
    return;
  }
  if (tab === "approvals") {
    if (approvalsData.configured === false) { el.innerHTML = `<div class="empty">Approvals proxy disabled</div>`; return; }
    if (approvalsData.error) { el.innerHTML = `<div class="empty error-text">${esc(approvalsData.error)}</div>`; return; }
    const pending = (approvalsData.pending || []).filter(a => matchesSearch(a.tool, a.run_id, a.scope, a.reason));
    if (!pending.length) { el.innerHTML = `<div class="empty">No pending approvals</div>`; return; }
    el.innerHTML = pending.map(a => `<div class="item ${a.id===selectedApproval?"active":""}" data-id="${esc(a.id)}">
      <div class="title">${esc(a.tool)}</div>
      <div class="meta"><span>${esc(a.status)}</span><span>${esc(a.run_id||"")}</span><span>${esc(a.scope||"")}</span></div>
    </div>`).join("");
    el.querySelectorAll(".item").forEach(node => node.onclick = () => { selectedApproval = node.dataset.id; renderSidebar(); renderApprovals(); });
    return;
  }
  if (tab === "datasets") {
    const visible = datasets.filter(d => matchesSearch(d.name, d.path));
    if (!visible.length) { el.innerHTML = `<div class="empty">No datasets</div>`; return; }
    el.innerHTML = visible.map(d => `<div class="item ${d.path===selectedDataset?"active":""}" data-id="${esc(d.path)}">
      <div class="title">${esc(d.name)}</div>
      <div class="meta"><span>${d.total} cases</span></div>
    </div>`).join("");
    el.querySelectorAll(".item").forEach(node => node.onclick = () => { selectedDataset = node.dataset.id; datasetReport = null; renderSidebar(); renderDataset(); });
    return;
  }
  if (tab === "evals") {
    const visible = evalReports.filter(r => matchesSearch(r.name, r.path));
    if (!visible.length) { el.innerHTML = `<div class="empty">No eval reports</div>`; return; }
    el.innerHTML = visible.map(r => `<div class="item ${r.path===selectedReport?"active":""}" data-id="${esc(r.path)}">
      <div class="title">${esc(r.name)}</div>
      <div class="meta"><span class="${r.failed?"badge-bad":"badge-ok"}">${r.passed}/${r.total} passed</span><span>${r.failed} failed</span></div>
    </div>`).join("");
    el.querySelectorAll(".item").forEach(node => node.onclick = () => { selectedReport = node.dataset.id; renderSidebar(); renderEvalReport(evalReports.find(r => r.path === selectedReport)); });
    return;
  }
  if (tab === "online-evals") {
    const visible = (onlineEvalsData.rules || []).filter(r => matchesSearch(r.rule_set, r.rule_id, r.last_run_id));
    if (!visible.length) { el.innerHTML = `<div class="empty">No online evals</div>`; return; }
    el.innerHTML = visible.map(r => `<div class="item">
      <div class="title">${esc((r.rule_set ? r.rule_set + " / " : "") + r.rule_id)}</div>
      <div class="meta"><span class="${r.failed ? "badge-bad" : "badge-ok"}">${r.passed}/${r.total} passed</span><span>${r.failed} failed</span></div>
    </div>`).join("");
    return;
  }
  if (tab === "traces") {
    const visible = traces.filter(t => matchesSearch(t.name, t.run_id, t.trace_id, (t.kinds||[]).join(" "), (t.annotation_labels||[]).join(" ")));
    if (!visible.length) { el.innerHTML = `<div class="empty">No traces</div>`; return; }
    el.innerHTML = visible.map(t => {
      const anns = (t.annotation_labels||[]).map(l => `<span class="pill">${esc(l)}</span>`).join("");
      const evalBadge = (t.eval_failed||t.eval_passed) ? `<span class="${t.eval_failed?"badge-bad":"badge-ok"}">eval ${t.eval_passed||0}/${(t.eval_passed||0)+(t.eval_failed||0)}</span>` : "";
      return `<div class="item ${t.trace_id===selectedTrace?"active":""}" data-id="${esc(t.trace_id)}">
      <div class="title">${esc(t.name)}</div>
      <div class="meta"><span class="${t.has_error?"badge-bad":"badge-ok"}">${t.has_error?"error":"ok"}</span><span>${t.span_count} spans</span><span>${fmtMs(t.duration_ms)}</span><span>${esc(t.run_id||"")}</span>${anns}${evalBadge}</div>
    </div>`;
    }).join("");
    el.querySelectorAll(".item").forEach(node => node.onclick = () => { selectedTrace = node.dataset.id; selectedSpan = null; renderSidebar(); loadTrace(selectedTrace); });
  } else {
    const visible = runs.filter(r => matchesSearch(r.run_id, r.status));
    if (!visible.length) { el.innerHTML = `<div class="empty">No journal runs</div>`; return; }
    el.innerHTML = visible.map(r => `<div class="item ${r.run_id===selectedTrace?"active":""}" data-id="${esc(r.run_id)}">
      <div class="title">${esc(r.run_id)}</div>
      <div class="meta"><span>${esc(r.status)}</span><span>${r.effects ?? 0} effects</span><span>${fmtTime(r.started_ms)}</span></div>
    </div>`).join("");
    el.querySelectorAll(".item").forEach(node => node.onclick = () => { selectedTrace = node.dataset.id; renderSidebar(); loadRun(selectedTrace); });
  }
}

function messageText(content) {
  if (typeof content === "string") return content;
  if (Array.isArray(content)) {
    return content.map(b => {
      if (typeof b === "string") return b;
      if (b && typeof b === "object" && typeof b.text === "string") return b.text;
      if (b && typeof b === "object" && b.type) return b.type === "tool_use" ? `[tool_use ${b.name || ""}: ${JSON.stringify(b.input || {})}]` : (b.type || "");
      return typeof b === "object" ? JSON.stringify(b) : String(b ?? "");
    }).filter(Boolean).join("\n");
  }
  if (content && typeof content === "object") return JSON.stringify(content, null, 2);
  return String(content ?? "");
}

function flattenMessages(messages) {
  if (!Array.isArray(messages)) return [];
  let flat = messages;
  if (flat.length && flat.every(Array.isArray)) flat = flat.flat();
  return flat.map(m => (m && typeof m === "object") ? m : {role:"message", content:String(m ?? "")});
}

function renderBubble(role, text, raw) {
  const safeRole = String(role || "message");
  const lower = safeRole.toLowerCase();
  const cls = ["assistant","system","user","tool"].includes(lower) ? lower : "other";
  const name = raw && raw.name ? ` <span class="pill">${esc(raw.name)}</span>` : "";
  return `<div class="bubble ${cls}"><span class="role">${esc(safeRole)}${name}</span><pre>${esc(text)}</pre></div>`;
}

async function loadDialogue(traceId) {
  const data = await getJSON(`/api/traces/${encodeURIComponent(traceId)}`);
  const spans = (data.spans || []).slice().sort((a,b) => (a.start_ms || 0) - (b.start_ms || 0));
  if (!spans.length) { $("content").innerHTML = `<div class="empty">Trace not found</div>`; return; }
  const root = spans.find(s => !s.parent_span_id) || spans[0];
  const events = [];
  for (const s of spans) {
    if (s.kind === "LLM") {
      let msgs = [];
      if (s.input && Array.isArray(s.input.messages)) msgs = flattenMessages(s.input.messages);
      else if (s.input && Array.isArray(s.input.prompts)) msgs = s.input.prompts.map(p => ({role:"user", content:p}));
      else if (s.input && typeof s.input.prompt === "string") msgs = [{role:"user", content:s.input.prompt}];
      let outputText = null;
      if (s.output && typeof s.output === "object") {
        if (typeof s.output.text === "string") outputText = s.output.text;
        else if (Array.isArray(s.output.content)) outputText = messageText(s.output.content);
      } else if (typeof s.output === "string") {
        outputText = s.output;
      }
      events.push({type:"llm", span:s, messages:msgs, output:outputText});
    } else if (s.kind === "TOOL" || s.kind === "RETRIEVER") {
      events.push({type:s.kind.toLowerCase(), span:s});
    }
  }
  const cards = events.map(e => {
    const s = e.span;
    if (e.type === "llm") {
      const model = (s.input && s.input.model) || (s.attributes && (s.attributes["llm.model_name"] || s.attributes["jackline.target"])) || s.name;
      const bubbles = e.messages.map(m => {
        let body = m.content ?? m.text;
        if (body === undefined && m.tool_calls) body = JSON.stringify(m.tool_calls, null, 2);
        return renderBubble(m.role || m.type, messageText(body), m);
      }).join("");
      const out = e.output ? renderBubble("assistant", e.output) : "";
      return `<div class="card"><div class="card-head"><span>LLM · ${esc(model)}</span><span class="pill">${fmtMs(s.duration_ms)} · ${esc(s.status || "")}</span></div>
        <div class="spans">${bubbles || `<div class="kv">No recorded messages in this span.</div>`}${out}</div></div>`;
    }
    const name = (s.attributes && (s.attributes["tool.name"] || s.attributes["retriever.name"])) || s.name;
    const out = typeof s.output === "string" ? s.output : JSON.stringify(s.output, null, 2);
    return `<div class="card"><div class="card-head"><span>${e.type === "tool" ? "TOOL" : "RETRIEVER"} · ${esc(name)}</span><span class="pill">${fmtMs(s.duration_ms)}</span></div>
      <div class="spans"><div class="detail-grid">
        <div><div class="kv">Input</div><pre>${esc(JSON.stringify(s.input, null, 2))}</pre></div>
        <div><div class="kv">Output</div><pre>${esc(out)}</pre></div>
      </div></div></div>`;
  }).join("");
  $("content").innerHTML = `<div class="card"><div class="card-head"><span>${esc(root.name || traceId)}</span><span class="pill">${esc(root.run_id || data.trace_id)} · dialogue</span></div>
    <div class="spans"><div class="kv">Reconstructed from recorded LLM messages, tool calls and retriever spans (${events.length} events).</div></div></div>${cards || `<div class="empty">No dialogue events found.</div>`}`;
}

function renderCompareView() {
  const content = $("content");
  if (!traces.length) { content.innerHTML = `<div class="empty">Need at least one trace to compare.</div>`; return; }
  const opts = (selected) => traces.map(t => `<option value="${esc(t.trace_id)}" ${t.trace_id===selected?"selected":""}>${esc(t.name)} — ${esc(t.run_id || t.trace_id)}</option>`).join("");
  content.innerHTML = `<div class="card"><div class="card-head"><span>Before / after trace diff</span><span class="pill">semantic span diff</span></div>
    <div class="spans"><div style="display:flex;gap:8px;flex-wrap:wrap;align-items:center">
      <label class="kv">Before <select id="cmpLeft" style="background:#0b1220;color:var(--text);border:1px solid var(--line);border-radius:5px;padding:4px">${opts(compareLeft)}</select></label>
      <label class="kv">After <select id="cmpRight" style="background:#0b1220;color:var(--text);border:1px solid var(--line);border-radius:5px;padding:4px">${opts(compareRight)}</select></label>
      <button id="cmpRun">Compare</button>
    </div></div></div><div id="diffResult"></div>`;
  $("cmpLeft").onchange = () => { compareLeft = $("cmpLeft").value; renderSidebar(); };
  $("cmpRight").onchange = () => { compareRight = $("cmpRight").value; renderSidebar(); };
  $("cmpRun").onclick = () => { compareLeft = $("cmpLeft").value; compareRight = $("cmpRight").value; renderSidebar(); loadDiff(compareLeft, compareRight); };
  if (compareLeft && compareRight) loadDiff(compareLeft, compareRight);
}

async function loadDiff(left, right) {
  const box = $("diffResult");
  if (!box) return;
  let diff;
  try { diff = await getJSON(`/api/diff?left=${encodeURIComponent(left)}&right=${encodeURIComponent(right)}`); }
  catch (e) { box.innerHTML = `<div class="card"><div class="spans error-text">${esc(e.message || e)}</div></div>`; return; }
  const s = diff.summary || {};
  const badge = (st) => st === "added" ? "badge-ok" : st === "removed" ? "badge-bad" : st === "changed" ? "badge-warn" : "kv";
  const rows = (diff.rows || []).map(row => {
    const changed = row.status !== "same";
    const side = (span, label) => span ? `<div><div class="kv">${label} (${esc(span.status || "")}${span.error?` — ${esc(span.error)}`:""})</div><pre>${esc(JSON.stringify({input:span.input, output:span.output}, null, 2))}</pre></div>` : `<div class="kv">${label}: absent</div>`;
    return `<div style="padding:7px 0;border-bottom:1px solid var(--line)">
      <div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap">
        <span class="${badge(row.status)}">${esc(row.status.toUpperCase())}</span>
        <b>${esc(row.key)}</b>
        ${(row.changes||[]).filter(c => c !== row.status).map(c => `<span class="pill">${esc(c)}</span>`).join("")}
        <span class="kv">${row.left?fmtMs(row.left.duration_ms):""}${row.left&&row.right?" → ":""}${row.right?fmtMs(row.right.duration_ms):""}</span>
      </div>
      ${changed ? `<div class="detail-grid" style="margin-top:6px">${side(row.left, "Before")}${side(row.right, "After")}</div>` : ""}
    </div>`;
  }).join("");
  box.innerHTML = `<div class="card"><div class="card-head"><span>Diff</span><span class="pill">${s.changed || 0} changed · ${s.added || 0} added · ${s.removed || 0} removed · ${s.same || 0} same</span></div>
    <div class="spans">${rows || `<div class="empty">No spans</div>`}</div></div>`;
}

function renderConversation(s) {
  const msgs = s && s.input && Array.isArray(s.input.messages) ? flattenMessages(s.input.messages) : null;
  if (!msgs || !msgs.length) return "";
  return `<div class="card"><div class="card-head"><span>Conversation (${msgs.length})</span><span class="pill">reconstructed from recorded input</span></div>
    <div class="spans">${msgs.map(m => renderBubble(m.role || m.type, messageText(m.content ?? m.text), m)).join("")}</div></div>`;
}

function renderApprovals() {
  const content = $("content");
  const data = approvalsData;
  if (data.configured === false) {
    content.innerHTML = `<div class="empty">Approvals queue is disabled. Start with <code>jackline ui --gateway-url http://127.0.0.1:8080 --admin-key-env JACKLINE_ADMIN_KEY</code>; the admin key stays server-side.</div>`;
    return;
  }
  if (data.error) { content.innerHTML = `<div class="empty error-text">${esc(data.error)}</div>`; return; }
  const requiredNum = Number(data.required_approvals ?? 1);
  const required = Number.isFinite(requiredNum) && requiredNum > 0 ? Math.floor(requiredNum) : 1;
  const requiredText = esc(String(required));
  const card = (a, pending) => {
    const votes = a.votes || [];
    const approved = votes.filter(v => v.decision === "approved").length;
    const remaining = a.remaining_approvals != null ? a.remaining_approvals : Math.max(0, required - approved);
    const args = esc(JSON.stringify(a.arguments ?? {}, null, 2));
    const labels = (a.labels || []).map(l => `<span class="pill">${esc(l)}</span>`).join(" ");
    const voteText = votes.length ? votes.map(v => `${esc(v.actor)}:${esc(v.decision)}`).join(", ") : "none";
    const actions = pending ? `<div style="display:flex;gap:6px;margin-top:6px;flex-wrap:wrap">
        <input id="apprReason-${esc(a.id)}" placeholder="reason (optional)" style="background:#0b1220;color:var(--text);border:1px solid var(--line);border-radius:5px;padding:4px 6px;flex:1;min-width:160px">
        <button data-approve="${esc(a.id)}">Approve</button>
        <button class="secondary" data-deny="${esc(a.id)}">Deny</button>
      </div>` : "";
    return `<div class="card" data-approval="${esc(a.id)}" style="${a.id===selectedApproval?"outline:1px solid #60a5fa":""}">
      <div class="card-head"><span>${esc(a.tool)}</span><span class="pill ${pending?"badge-warn":a.status==="approved"?"badge-ok":"badge-bad"}">${esc(a.status)}</span></div>
      <div class="spans">
        <div class="kv">id ${esc(a.id)} · run ${esc(a.run_id||"")} · scope ${esc(a.scope||"")} · requested ${fmtTime(a.requested_at_ms)} · expires ${fmtTime(a.expires_at_ms)}</div>
        <div style="padding:4px 0">${esc(a.reason || "")}</div>
        <div>${labels}</div>
        ${pending ? `<div class="kv">Quorum: ${esc(String(approved))}/${requiredText} approved · remaining ${esc(String(remaining))} · votes: ${voteText}</div>` : `<div class="kv">decided by ${esc(a.by || "—")} · ${esc(a.decision_reason || "")} · votes: ${voteText}</div>`}
        <pre>${args}</pre>
        ${actions}
      </div></div>`;
  };
  const pending = data.pending || [];
  const recent = data.recent || [];
  content.innerHTML = `<div class="card"><div class="card-head"><span>Pending approvals (${esc(String(pending.length))})</span><span class="pill">required approvals: ${requiredText}</span></div><div class="spans"><div class="kv">Decisions are proxied server-side to the gateway admin API; the browser never sees the admin key.</div></div></div>
    ${pending.map(a => card(a, true)).join("") || `<div class="empty">No pending approvals.</div>`}
    <div class="card"><div class="card-head"><span>Recent approvals (${esc(String(recent.length))})</span></div><div class="spans"></div></div>
    ${recent.map(a => card(a, false)).join("") || `<div class="empty">No recent approvals.</div>`}`;
  const decide = async (id, action) => {
    const reasonInput = document.getElementById(`apprReason-${id}`);
    const body = reasonInput && reasonInput.value.trim() ? {reason: reasonInput.value.trim()} : {};
    try {
      const r = await fetch(`/api/approvals/${encodeURIComponent(id)}/${action}`, {method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify(body)});
      const d = await r.json();
      if (!r.ok) throw new Error(d.error && typeof d.error === "object" ? (d.error.message || JSON.stringify(d.error)) : (d.error || "request failed"));
      await refresh();
    } catch (err) { alert(err.message || String(err)); }
  };
  content.querySelectorAll("[data-approve]").forEach(btn => btn.onclick = () => decide(btn.dataset.approve, "approve"));
  content.querySelectorAll("[data-deny]").forEach(btn => btn.onclick = () => decide(btn.dataset.deny, "deny"));
}

function renderDataset() {
  const d = datasets.find(x => x.path === selectedDataset);
  if (!d) { $("content").innerHTML = `<div class="empty">Configure datasets with jackline ui --dataset FILE|DIR.</div>`; return; }
  const expectText = (c) => JSON.stringify(c.expect || {});
  const cases = (d.cases || []).map(c => `<div style="padding:6px 0;border-bottom:1px solid var(--line)">
    <b>${esc(c.id)}</b> <span class="kv">run ${esc(c.run_id)}</span>
    ${c.annotation && c.annotation.label ? `<span class="pill">${esc(c.annotation.label)}</span>` : ""}
    <div class="kv" style="margin-top:2px">expect ${esc(expectText(c))}</div>
  </div>`).join("");
  let reportHtml = "";
  if (datasetReport && datasetReport.path === d.path && !datasetReport.error) {
    const rep = datasetReport.report || datasetReport;
    const rows = (rep.cases || []).map(c => `<div style="padding:5px 0;border-bottom:1px solid var(--line)">
      <span class="${c.passed?"badge-ok":"badge-bad"}">${c.passed?"PASS":"FAIL"}</span> ${esc(c.id)}
      ${(c.checks||[]).filter(x=>!x.passed).map(x=>`<span class="error-text"> · ${esc(x.name)}: ${esc(x.detail || "failed")}</span>`).join("")}
    </div>`).join("");
    reportHtml = `<div class="card"><div class="card-head"><span>Run result</span><span class="pill ${rep.failed?"badge-bad":"badge-ok"}">${rep.passed}/${rep.total} passed</span></div><div class="spans">${rows}</div></div>`;
  } else if (datasetReport && datasetReport.path === d.path && datasetReport.error) {
    reportHtml = `<div class="error-text">${esc(datasetReport.error)}</div>`;
  }
  $("content").innerHTML = `<div class="card"><div class="card-head"><span>${esc(d.name)}</span><span class="pill">${d.total} cases</span></div>
    <div class="spans"><div style="display:flex;gap:8px;align-items:center"><button id="dsRun">Run eval</button><span class="kv">Evaluates recorded/replayed journal cases only; no agent or judge execution.</span></div>
    <div id="dsReport">${reportHtml}</div></div></div>
    <div class="card"><div class="card-head"><span>Cases</span></div><div class="spans">${cases || `<div class="empty">No cases</div>`}</div></div>`;
  $("dsRun").onclick = async () => {
    $("dsRun").disabled = true;
    $("dsReport").innerHTML = `<div class="kv">Running…</div>`;
    try {
      const r = await fetch("/api/datasets/run", {method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify({path:d.path})});
      const data = await r.json();
      if (!r.ok) throw new Error(data.error || "eval failed");
      datasetReport = {path:d.path, report:data};
    } catch (err) {
      datasetReport = {path:d.path, error:err.message || String(err)};
    } finally {
      renderDataset();
    }
  };
}

function renderEvalReport(r) {
  if (!r) { $("content").innerHTML = ""; return; }
  const comp = r.comparison;
  let compHtml = "";
  if (comp) {
    const regressions = (comp.regressions || []).map(x => esc(x.id || x)).join(", ");
    const fixed = (comp.fixed || []).map(x => esc(x.id || x)).join(", ");
    compHtml = `<div class="card"><div class="card-head"><span>Baseline comparison</span></div><div class="spans">
      <div class="${regressions ? "error-text" : "badge-ok"}">Regressions: ${regressions || "none"}</div>
      <div class="badge-ok" style="margin-top:4px">Fixed: ${fixed || "none"}</div>
    </div></div>`;
  }
  const rows = (r.cases || []).map(c => {
    const failedChecks = (c.checks || []).filter(x => !x.passed);
    return `<div style="padding:7px 0;border-bottom:1px solid var(--line)">
      <div style="display:grid;grid-template-columns:1fr 1fr 90px;gap:8px;align-items:center">
        <div><span class="${c.passed?"badge-ok":"badge-bad"}">${c.passed?"PASS":"FAIL"}</span> ${esc(c.id)}</div>
        <div class="kv">${esc(c.run_id)}</div>
        <div class="kv">${esc(c.status || "")}</div>
      </div>
      ${failedChecks.map(x => `<div class="error-text" style="margin-top:3px">${esc(x.name)}: ${esc(x.detail || "failed")}</div>`).join("")}
      ${(c.checks || []).filter(x => x.passed).length ? `<div class="kv" style="margin-top:3px">${(c.checks||[]).filter(x=>x.passed).map(x=>esc(x.name)).join(", ")}</div>` : ""}
    </div>`;
  }).join("");
  $("content").innerHTML = `<div class="card"><div class="card-head"><span>${esc(r.name)}</span><span class="pill ${r.failed?"badge-bad":"badge-ok"}">${r.passed}/${r.total} passed</span></div>
    <div class="spans">${rows || `<div class="empty">No cases</div>`}</div></div>${compHtml}`;
}

async function loadTrace(traceId) {
  const data = await getJSON(`/api/traces/${encodeURIComponent(traceId)}`);
  const spans = data.spans || [];
  if (!spans.length) { $("content").innerHTML = `<div class="empty">Trace not found</div>`; return; }
  let datasetList = [];
  try { datasetList = (await getJSON("/api/datasets")).datasets || []; } catch (_) { datasetList = []; }
  const start = Math.min(...spans.map(s => s.start_ms || 0));
  const end = Math.max(...spans.map(s => s.end_ms || start + 1));
  const total = Math.max(1, end - start);
  const byParent = new Map();
  spans.forEach(s => { const p = s.parent_span_id || ""; if (!byParent.has(p)) byParent.set(p, []); byParent.get(p).push(s); });
  const ordered = [];
  function walk(parent, depth) {
    (byParent.get(parent) || []).forEach(s => { ordered.push({s, depth}); walk(s.span_id, depth + 1); });
  }
  walk("", 0);
  spans.filter(s => !ordered.find(o => o.s===s)).forEach(s => ordered.push({s, depth:0}));
  const root = spans.find(s => !s.parent_span_id) || spans[0];
  const datasetOptions = datasetList.map(d => `<option value="${esc(d.path)}">${esc(d.name)} (${d.total})</option>`).join("");
  const promoteHtml = root.run_id && datasetList.length ? `
    <div style="display:flex;gap:6px;flex-wrap:wrap;align-items:center;margin-bottom:8px">
      <select id="promoteDataset" style="background:#0b1220;color:var(--text);border:1px solid var(--line);border-radius:5px;padding:4px 6px">${datasetOptions}</select>
      <input id="promoteExpect" placeholder="expect JSON (optional)" style="background:#0b1220;color:var(--text);border:1px solid var(--line);border-radius:5px;padding:4px 6px;flex:1;min-width:180px">
      <button class="secondary" id="promoteBtn">Add run to dataset</button>
      <span id="promoteMsg" class="kv"></span>
    </div>` : "";
  const traceAnns = (data.annotation_labels || []).map(l => `<span class="pill">${esc(l)}</span>`).join("");
  const traceEval = (data.eval_failed || data.eval_passed) ? `<span class="${data.eval_failed?"badge-bad":"badge-ok"}">eval ${data.eval_passed||0}/${(data.eval_passed||0)+(data.eval_failed||0)}</span>` : "";
  $("content").innerHTML = `
    <div class="card"><div class="card-head"><span>${esc(root.name)}</span><span class="pill">${esc(root.run_id || traceId)}</span></div>
    <div class="spans">${traceAnns} ${traceEval}${promoteHtml}${ordered.map(({s,depth}) => {
      const left = ((s.start_ms - start) / total) * 100;
      const width = Math.max(1, ((s.end_ms - s.start_ms) / total) * 100);
      const active = selectedSpan === s.span_id ? "active" : "";
      return `<div class="span-row ${active}" data-id="${esc(s.span_id)}">
        <div class="span-name" style="padding-left:${depth*14}px"><span class="kind" style="border-left:3px solid ${kindColor(s.kind)}">${esc(s.kind)}</span>${esc(s.name)} ${s.error?`<span class="error-text">• ${esc(s.error)}</span>`:""}</div>
        <div>${fmtMs(s.duration_ms)}</div>
        <div class="waterfall"><i style="left:${left}%;width:${width}%;background:${s.status==="ERROR"?"var(--bad)":kindColor(s.kind)}"></i></div>
      </div>`;
    }).join("")}</div></div>
    <div id="spanDetail"></div>`;
  document.querySelectorAll(".span-row").forEach(node => node.onclick = () => {
    selectedSpan = node.dataset.id;
    document.querySelectorAll(".span-row").forEach(n => n.classList.toggle("active", n.dataset.id === selectedSpan));
    renderSpanDetail(spans.find(s => s.span_id === selectedSpan));
  });
  if (ordered.length) { selectedSpan = ordered.find(o => o.depth === 1)?.s.span_id || root.span_id; renderSpanDetail(spans.find(s => s.span_id === selectedSpan)); document.querySelectorAll(".span-row").forEach(n => n.classList.toggle("active", n.dataset.id === selectedSpan)); }
  const promoteBtn = $("promoteBtn");
  if (promoteBtn) promoteBtn.onclick = async () => {
    let expect = {};
    const rawExpect = $("promoteExpect").value.trim();
    if (rawExpect) {
      try { expect = JSON.parse(rawExpect); } catch (_) { $("promoteMsg").textContent = "expect must be valid JSON"; return; }
      if (!expect || typeof expect !== "object" || Array.isArray(expect)) { $("promoteMsg").textContent = "expect must be a JSON object"; return; }
    }
    promoteBtn.disabled = true;
    $("promoteMsg").textContent = "Saving…";
    try {
      const r = await fetch("/api/datasets/promote", {method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify({path:$("promoteDataset").value, run_id:root.run_id, id:root.run_id, expect})});
      const result = await r.json();
      if (!r.ok) throw new Error(result.error || "promote failed");
      $("promoteMsg").textContent = `Added ${result.case.id} to ${result.name} (${result.total} cases, ${result.version})`;
    } catch (err) {
      $("promoteMsg").textContent = err.message || String(err);
      promoteBtn.disabled = false;
    }
  };
}

function renderSpanDetail(s) {
  if (!s) { $("spanDetail").innerHTML = ""; return; }
  $("spanDetail").innerHTML = `${renderConversation(s)}<div class="card"><div class="card-head"><span>${esc(s.name)}</span><span class="pill">${esc(s.kind)} · ${fmtMs(s.duration_ms)}</span></div>
    <div class="spans detail-grid">
      <div><div class="kv">Input</div><pre>${esc(JSON.stringify(s.input, null, 2))}</pre></div>
      <div><div class="kv">Output</div><pre>${esc(JSON.stringify(s.output, null, 2))}</pre></div>
      <div><div class="kv">Attributes</div><pre>${esc(JSON.stringify(s.attributes, null, 2))}</pre></div>
      <div><div class="kv">Timing</div><pre>${esc(JSON.stringify({start_ms:s.start_ms,end_ms:s.end_ms,status:s.status,error:s.error,span_id:s.span_id,parent_span_id:s.parent_span_id,trace_id:s.trace_id}, null, 2))}</pre></div>
    </div></div>
    <div id="annotationPanel"></div>`;
  loadAnnotations("annotationPanel", {target:"span", target_id:s.span_id, run_id:s.run_id, span_id:s.span_id, trace_id:s.trace_id}, `span_id=${encodeURIComponent(s.span_id)}`);
}

async function loadAnnotations(panelId, payload, query) {
  const box = $(panelId);
  if (!box) return;
  let data = {annotations: []};
  let agreement = null;
  try { data = await getJSON(`/api/annotations?${query}`); } catch (_) {}
  try { agreement = await getJSON("/api/annotations/agreement"); } catch (_) {}
  const inputStyle = "background:#0b1220;color:var(--text);border:1px solid var(--line);border-radius:5px;padding:4px 6px";
  const agreementLine = agreement && (agreement.pairwise || []).length
    ? `<div class="kv">Inter-annotator: ${agreement.pairwise.map(p => `${esc(p.left)} vs ${esc(p.right)} · agreement ${p.agreement} · kappa ${p.kappa === null ? "n/a" : p.kappa}`).join(" · ")}</div>`
    : "";
  const rows = (data.annotations || []).map(a => `<div style="padding:6px 0;border-bottom:1px solid var(--line)">
      <div><b>${esc(a.label)}</b> <span class="kv">${esc(a.author||"local")}</span>
        <span class="pill">${esc(a.status || "open")}</span>
        ${a.assignee ? `<span class="pill">@${esc(a.assignee)}</span>` : ""}
        ${a.adjudicated_label ? `<span class="pill">adjudicated: ${esc(a.adjudicated_label)}${a.adjudicated_by ? ` (${esc(a.adjudicated_by)})` : ""}</span>` : ""}
        ${(a.tags||[]).length?` <span class="pill">${esc((a.tags||[]).join(","))}</span>`:""}
        <span class="kv">${esc(a.id)}</span>
      </div>
      <div class="kv">${esc(a.note||"")}</div>
      ${a.adjudication_note ? `<div class="kv">Adjudication: ${esc(a.adjudication_note)}</div>` : ""}
      ${(a.comments||[]).map(c => `<div class="kv">💬 ${esc(c.author||"local")}: ${esc(c.body||"")}</div>`).join("")}
      <div style="display:flex;gap:6px;margin-top:4px;flex-wrap:wrap">
        <select data-ann-status="${esc(a.id)}" style="${inputStyle}">
          ${["open","in_progress","resolved"].map(st => `<option value="${st}" ${(a.status||"open")===st?"selected":""}>${st}</option>`).join("")}
        </select>
        <input data-ann-assignee="${esc(a.id)}" value="${esc(a.assignee||"")}" placeholder="assignee" style="${inputStyle};width:130px">
        <button class="secondary" data-ann-save="${esc(a.id)}">Update</button>
        <input data-ann-comment="${esc(a.id)}" placeholder="comment" style="${inputStyle};width:160px">
        <button class="secondary" data-ann-comment-save="${esc(a.id)}">Comment</button>
        <input data-ann-adjudicate="${esc(a.id)}" placeholder="adjudicated label" value="${esc(a.adjudicated_label||"")}" style="${inputStyle};width:140px">
        <button class="secondary" data-ann-adjudicate-save="${esc(a.id)}">Adjudicate</button>
      </div>
    </div>`).join("");
  box.innerHTML = `<div class="card"><div class="card-head"><span>Annotations (${(data.annotations||[]).length})</span></div>
    <div class="spans">
      ${agreementLine}
      ${rows}
      <div style="display:flex;gap:6px;margin-top:6px;flex-wrap:wrap">
        <input id="${panelId}-label" placeholder="label (good/bad/unsafe)" style="${inputStyle};flex:1;min-width:140px">
        <input id="${panelId}-note" placeholder="note" style="${inputStyle};flex:2;min-width:160px">
        <input id="${panelId}-tags" placeholder="tags (comma separated)" style="${inputStyle};flex:1;min-width:140px">
        <input id="${panelId}-assignee" placeholder="assignee" style="${inputStyle};width:120px">
        <button id="${panelId}-add">Annotate</button>
      </div>
    </div></div>`;
  box.querySelectorAll("[data-ann-save]").forEach(btn => btn.onclick = async () => {
    const id = btn.dataset.annSave;
    const status = box.querySelector(`[data-ann-status="${CSS.escape(id)}"]`).value;
    const assignee = box.querySelector(`[data-ann-assignee="${CSS.escape(id)}"]`).value.trim();
    const r = await fetch(`/api/annotations/${encodeURIComponent(id)}`, {method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify({status, assignee})});
    if (r.ok) await loadAnnotations(panelId, payload, query);
  });
  box.querySelectorAll("[data-ann-comment-save]").forEach(btn => btn.onclick = async () => {
    const id = btn.dataset.annCommentSave;
    const text = box.querySelector(`[data-ann-comment="${CSS.escape(id)}"]`).value.trim();
    if (!text) return;
    const r = await fetch(`/api/annotations/${encodeURIComponent(id)}/comment`, {method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify({text})});
    if (r.ok) await loadAnnotations(panelId, payload, query);
  });
  box.querySelectorAll("[data-ann-adjudicate-save]").forEach(btn => btn.onclick = async () => {
    const id = btn.dataset.annAdjudicateSave;
    const label = box.querySelector(`[data-ann-adjudicate="${CSS.escape(id)}"]`).value.trim();
    if (!label) return;
    const r = await fetch(`/api/annotations/${encodeURIComponent(id)}/adjudicate`, {method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify({label})});
    if (r.ok) await loadAnnotations(panelId, payload, query);
  });
  $(`${panelId}-add`).onclick = async () => {
    const label = $(`${panelId}-label`).value.trim();
    if (!label) return;
    const tags = $(`${panelId}-tags`).value.split(",").map(x => x.trim()).filter(Boolean);
    const body = {...payload, label, note: $(`${panelId}-note`).value.trim(), tags, assignee: $(`${panelId}-assignee`).value.trim() || null};
    const r = await fetch("/api/annotations", {method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify(body)});
    if (r.ok) await loadAnnotations(panelId, payload, query);
  };
}

function renderOnlineEvals() {
  const data = onlineEvalsData || {rules: [], records: [], total: 0};
  const rules = data.rules || [];
  if (!rules.length) {
    $("content").innerHTML = `<div class="empty">No online eval results. Run <code>jackline online-evals --rules rules.json --out online.jsonl</code> and start <code>jackline ui --online-eval online.jsonl</code>.</div>`;
    return;
  }
  const cards = rules.map(r => `<div class="card"><div class="card-head">
      <span>${esc((r.rule_set ? r.rule_set + " / " : "") + r.rule_id)}</span>
      <span class="pill ${r.failed ? "badge-bad" : "badge-ok"}">${r.passed}/${r.total} passed (${Math.round((r.pass_rate || 0) * 100)}%)</span>
    </div><div class="spans"><div class="kv">failed ${r.failed} · last run ${esc(r.last_run_id || "—")} · ${fmtTime(r.last_at_ms)}</div></div></div>`).join("");
  const rows = (data.records || []).slice(0, 50).map(rec => {
    const failed = (rec.checks || []).filter(c => !c.passed).map(c => `${esc(c.name)}: ${esc(c.detail || "failed")}`).join(" · ");
    return `<div style="padding:5px 0;border-bottom:1px solid var(--line)">
      <span class="${rec.passed ? "badge-ok" : "badge-bad"}">${rec.passed ? "PASS" : "FAIL"}</span>
      <b>${esc((rec.rule_set ? rec.rule_set + " / " : "") + rec.rule_id)}</b>
      <span class="kv">${esc(rec.run_id || "")} · ${fmtTime(rec.at_ms)}</span>
      ${rec.passed ? "" : `<div class="kv">${failed || "failed"}</div>`}
    </div>`;
  }).join("");
  $("content").innerHTML = cards + `<div class="card"><div class="card-head"><span>Recent online evals (${(data.records || []).length})</span></div>
    <div class="spans">${rows || '<div class="empty">No records</div>'}</div></div>`;
}

async function loadRun(runId) {
  const data = await getJSON(`/api/journal/runs/${encodeURIComponent(runId)}`);
  const entries = data.entries || [];
  let health = {playground:false};
  try { health = await getJSON("/api/health"); } catch (_) {}
  const inputStyle = "width:100%;background:#0b1220;color:var(--text);border:1px solid var(--line);border-radius:6px;padding:7px;font:inherit;margin:5px 0";
  $("content").innerHTML = `<div id="postmortemPanel"></div>
    ${health.playground ? `<div class="card"><div class="card-head"><span>Playground</span><span class="pill">live agent · hard budget</span></div>
      <div class="spans">
        <div class="kv">Re-runs the recorded input args with this run's policy/grants. Tool calls are real; edits are for the first prompt/system. A hard budget caps spend.</div>
        <textarea id="pgPrompt" placeholder="Optional replacement user prompt" style="${inputStyle};min-height:64px"></textarea>
        <textarea id="pgSystem" placeholder="Optional replacement system prompt" style="${inputStyle};min-height:48px"></textarea>
        <button id="pgRun">Run playground</button>
        <div id="pgResult" style="margin-top:8px"></div>
      </div></div>` : ""}
    <div class="card"><div class="card-head"><span>Journal run ${esc(runId)}</span><span class="pill">${entries.length} entries</span></div>
    <div class="spans">${entries.map(e => `<div class="span-row" style="grid-template-columns:1fr 120px 80px"><div class="span-name"><span class="kind">${esc(e.kind)}</span>${esc((e.identity && (e.identity.task_path+"#"+e.identity.seq)) || e.target || "")}</div><div>${esc(e.effect_kind || "")}</div><div>${esc(e.status || "")}</div></div>`).join("")}</div></div>
    <div id="runAnnotationPanel"></div>`;
  if (health.playground) {
    $("pgRun").onclick = async () => {
      const btn = $("pgRun");
      const box = $("pgResult");
      btn.disabled = true;
      box.innerHTML = `<div class="kv">Running…</div>`;
      try {
        const r = await fetch("/api/playground", {method:"POST", headers:{"content-type":"application/json"}, body:JSON.stringify({
          run_id: runId,
          prompt: $("pgPrompt").value || null,
          system: $("pgSystem").value || null,
        })});
        const d = await r.json();
        if (!r.ok) throw new Error(d.error || "playground failed");
        const fmt = (v) => typeof v === "string" ? v : JSON.stringify(v, null, 2);
        const spent = d.spent && d.spent.usd != null ? `$${Number(d.spent.usd).toFixed(4)}` : (d.spent && d.spent.usd_micros != null ? `$${(d.spent.usd_micros / 1e6).toFixed(4)}` : "—");
        box.innerHTML = `<div class="card"><div class="card-head"><span>${esc(d.new_run_id)}</span><span class="pill ${d.status === "completed" ? "badge-ok" : "badge-bad"}">${esc(d.status)}</span></div>
          <div class="spans detail-grid">
            <div><div class="kv">Before · ${esc(d.old && d.old.status)}</div><pre>${esc(fmt(d.old && d.old.output))}</pre></div>
            <div><div class="kv">After · ${esc(d.status)} · ${esc(spent)}</div><pre>${esc(fmt(d.value))}</pre></div>
          </div></div>`;
      } catch (err) {
        box.innerHTML = `<div class="error-text">${esc(err.message || err)}</div>`;
      } finally {
        btn.disabled = false;
      }
    };
  }
  loadPostmortem(runId);
  loadAnnotations("runAnnotationPanel", {target:"run", target_id:runId, run_id:runId}, `run_id=${encodeURIComponent(runId)}`);
}

async function loadPostmortem(runId) {
  const box = $("postmortemPanel");
  if (!box) return;
  try {
    const p = await getJSON(`/api/postmortem/${encodeURIComponent(runId)}`);
    const c = p.counts || {};
    box.innerHTML = `<div class="card"><div class="card-head"><span>Postmortem</span><span class="pill ${p.tampered ? "badge-bad" : "badge-ok"}">${esc(p.status)}</span></div>
      <div class="spans">
        <div class="kv">${c.effects || 0} effects · ${c.tool_calls || 0} tools · ${c.llm_calls || 0} LLM · ${c.refusals || 0} refusals · ${c.approvals_denied || 0} denied · ${fmtMs(p.duration_ms)} · $${Number(p.spent_usd || 0).toFixed(6)}</div>
        ${(p.findings || []).map(f => `<div style="padding:2px 0">• ${esc(f)}</div>`).join("")}
      </div></div>`;
  } catch (_) {
    box.innerHTML = "";
  }
}

$("tabTraces").onclick = () => { tab = "traces"; selectedTrace = null; selectedSpan = null; refresh(); };
$("tabRuns").onclick = () => { tab = "runs"; selectedTrace = null; refresh(); };
$("tabDialogue").onclick = () => { tab = "dialogue"; selectedDialogue = null; refresh(); };
$("tabEvals").onclick = () => { tab = "evals"; selectedReport = null; refresh(); };
$("tabOnlineEvals").onclick = () => { tab = "online-evals"; refresh(); };
$("tabDatasets").onclick = () => { tab = "datasets"; selectedDataset = null; datasetReport = null; refresh(); };
$("tabApprovals").onclick = () => { tab = "approvals"; selectedApproval = null; refresh(); };
$("tabCompare").onclick = () => { tab = "compare"; refresh(); };
$("refresh").onclick = () => refresh();
$("search").oninput = (e) => { searchQuery = e.target.value.trim().toLowerCase(); renderSidebar(); };
$("traceFilter").onchange = (e) => { traceFilter = e.target.value; refresh(); };
$("live").onchange = (e) => {
  if (liveTimer) { clearInterval(liveTimer); liveTimer = null; }
  if (e.target.checked) liveTimer = setInterval(refresh, 2000);
};
refresh();
</script>
</body>
</html>
"""
