"""Read-only MCP server exposing Jackline runs, datasets, evals and annotations.

Runs over stdio (newline-delimited JSON-RPC 2.0) as `jackline mcp --journal DB
[--dataset FILE|DIR]... [--annotations FILE] [--eval-report FILE]...`, so a
coding agent (Claude Code, Codex, Cursor, ...) can inspect why a run was
blocked, read eval reports and annotations, or run deterministic evals over a
configured dataset. It never executes agents or writes to the journal.
"""

from __future__ import annotations

import json
import sys
from collections.abc import Iterable
from pathlib import Path
from typing import Any, TextIO

from . import __version__
from . import annotations as _annotations
from . import evals as _evals
from . import journal as _journal

__all__ = ["JacklineMcp", "handle", "serve"]

PROTOCOL_VERSION = "2025-06-18"

_RUN_ID_SCHEMA = {"type": "object", "properties": {"run_id": {"type": "string"}}, "required": ["run_id"]}
_DATASET_SCHEMA = {
    "type": "object",
    "properties": {"dataset": {"type": "string", "description": "Configured dataset name or path"}},
    "required": ["dataset"],
}


class JacklineMcp:
    """The read-only Jackline MCP backend, independent of stdio transport."""

    def __init__(
        self,
        *,
        journal: Any = "jackline.db",
        datasets: Iterable[str | Path] | None = None,
        annotations: str | Path | None = None,
        eval_reports: Iterable[str | Path] | None = None,
    ):
        self.journal = journal
        self.dataset_paths = [str(Path(p).resolve()) for p in (datasets or [])]
        self.annotations_path = Path(annotations) if annotations else None
        self.eval_report_paths = [str(Path(p).resolve()) for p in (eval_reports or [])]

    # -- datasets / reports -------------------------------------------------

    def _datasets(self) -> list[dict[str, Any]]:
        files: list[Path] = []
        for raw in self.dataset_paths:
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
            out.append({"name": name, "path": key, "total": len(cases), "cases": cases})
        return sorted(out, key=lambda d: (d["name"], d["path"]))

    def _choose_dataset(self, wanted: str) -> dict[str, Any]:
        candidates = self._datasets()
        chosen = next(
            (d for d in candidates if d["name"] == wanted or d["path"] == wanted),
            None,
        )
        if chosen is None:
            raise ValueError(
                "dataset is not configured in this server; configure with `jackline mcp --dataset FILE|DIR`"
            )
        return chosen

    def _reports(self) -> list[dict[str, Any]]:
        out: list[dict[str, Any]] = []
        for raw in self.eval_report_paths:
            path = Path(raw)
            if path.is_dir():
                files = sorted(path.glob("*.json"))
            elif path.is_file():
                files = [path]
            else:
                files = []
            for file in files:
                try:
                    data = json.loads(file.read_text(encoding="utf-8"))
                except (OSError, json.JSONDecodeError):
                    continue
                out.append({"path": str(file.resolve()), "name": path.name, "report": data})
        return out

    def _annotations(self) -> Path:
        if self.annotations_path is not None:
            return self.annotations_path
        return _annotations.default_path(self.journal if isinstance(self.journal, (str, Path)) else None)

    # -- tools ---------------------------------------------------------------

    def tool_definitions(self) -> list[dict[str, Any]]:
        return [
            {
                "name": "list_runs",
                "description": "List Jackline journal runs with status, refusals, tools and effects.",
                "inputSchema": {"type": "object", "properties": {}},
            },
            {
                "name": "show_run",
                "description": "Show a journal run's summary and verified journal entries.",
                "inputSchema": _RUN_ID_SCHEMA,
            },
            {
                "name": "list_datasets",
                "description": "List datasets configured for this MCP server.",
                "inputSchema": {"type": "object", "properties": {}},
            },
            {
                "name": "show_dataset",
                "description": "Show the cases of a configured dataset by name or path.",
                "inputSchema": _DATASET_SCHEMA,
            },
            {
                "name": "run_eval",
                "description": "Run deterministic evals over a configured dataset against the journal.",
                "inputSchema": _DATASET_SCHEMA,
            },
            {
                "name": "list_annotations",
                "description": "List human annotations (optionally filtered by run_id, label or status).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "run_id": {"type": "string"},
                        "label": {"type": "string"},
                        "status": {"type": "string"},
                    },
                },
            },
            {
                "name": "list_eval_reports",
                "description": "List eval reports configured for this MCP server.",
                "inputSchema": {"type": "object", "properties": {}},
            },
            {
                "name": "show_eval_report",
                "description": "Show a configured eval report by path or name.",
                "inputSchema": {
                    "type": "object",
                    "properties": {"report": {"type": "string", "description": "Report path or name"}},
                    "required": ["report"],
                },
            },
        ]

    def call_tool(self, name: str, arguments: dict[str, Any] | None = None) -> Any:
        args = arguments or {}
        if not isinstance(args, dict):
            raise ValueError("tool arguments must be an object")
        if name == "list_runs":
            runs = []
            for run_id in _journal.runs(journal=self.journal):
                try:
                    snap = _evals._run_snapshot(str(run_id), self.journal)
                except Exception as exc:
                    runs.append({"run_id": str(run_id), "error": str(exc)})
                    continue
                runs.append(
                    {
                        "run_id": str(run_id),
                        "status": snap["status"],
                        "refused": snap["refused"],
                        "refusals": snap["refusals"],
                        "tools": snap["tools"],
                        "effects": snap["effects"],
                        "usd_micros": snap["usd_micros"],
                    }
                )
            return {"runs": runs}
        if name == "show_run":
            run_id = _required_str(args, "run_id")
            snap = _evals._run_snapshot(run_id, self.journal)
            return {"run_id": run_id, **snap}
        if name == "list_datasets":
            return {"datasets": [{"name": d["name"], "path": d["path"], "total": d["total"]} for d in self._datasets()]}
        if name == "show_dataset":
            chosen = self._choose_dataset(_required_str(args, "dataset"))
            return {"name": chosen["name"], "path": chosen["path"], "total": chosen["total"], "cases": chosen["cases"]}
        if name == "run_eval":
            chosen = self._choose_dataset(_required_str(args, "dataset"))
            if isinstance(self.journal, (str, Path)):
                report = _evals.run_eval(chosen["cases"], journal=self.journal, name=chosen["name"])
            else:
                report = _evals.run_eval(chosen["cases"], journal=self.journal, name=chosen["name"])
            return report
        if name == "list_annotations":
            path = self._annotations()
            rows = _annotations.all(
                path,
                run_id=args.get("run_id") if isinstance(args.get("run_id"), str) else None,
                label=args.get("label") if isinstance(args.get("label"), str) else None,
                status=args.get("status") if isinstance(args.get("status"), str) else None,
            )
            return {"annotations": rows}
        if name == "list_eval_reports":
            return {
                "reports": [
                    {
                        "path": r["path"],
                        "name": r["name"],
                        "type": r["report"].get("type") if isinstance(r["report"], dict) else None,
                    }
                    for r in self._reports()
                ]
            }
        if name == "show_eval_report":
            wanted = _required_str(args, "report")
            chosen = next((r for r in self._reports() if r["path"] == wanted or r["name"] == wanted), None)
            if chosen is None:
                raise ValueError(f"eval report `{wanted}` is not configured in this server")
            return chosen["report"]
        raise KeyError(f"unknown tool `{name}`")


def _required_str(args: dict[str, Any], key: str) -> str:
    value = args.get(key)
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"argument `{key}` must be a non-empty string")
    if len(value) > 512 or any(ord(c) < 32 for c in value):
        raise ValueError(f"argument `{key}` is invalid")
    return value.strip()


def _tool_result(value: Any, *, error: bool = False) -> dict[str, Any]:
    result: dict[str, Any] = {
        "content": [{"type": "text", "text": json.dumps(value, ensure_ascii=False, default=str)}],
        "isError": error,
    }
    if isinstance(value, dict) and not error:
        result["structuredContent"] = value
    return result


def handle(server: JacklineMcp, message: dict[str, Any]) -> dict[str, Any] | None:
    """Handle one JSON-RPC message; returns a response, or None for notifications."""
    method = message.get("method")
    request_id = message.get("id")
    params = message.get("params") if isinstance(message.get("params"), dict) else {}
    if method is None:
        return {"jsonrpc": "2.0", "id": request_id, "error": {"code": -32600, "message": "invalid request"}}
    if method.startswith("notifications/"):
        return None
    if method == "initialize":
        requested = params.get("protocolVersion")
        version = requested if isinstance(requested, str) and requested else PROTOCOL_VERSION
        return {
            "jsonrpc": "2.0",
            "id": request_id,
            "result": {
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": False}},
                "serverInfo": {"name": "jackline", "version": __version__},
                "instructions": "Read-only access to Jackline journal runs, datasets, deterministic evals, annotations and eval reports.",
            },
        }
    if method == "ping":
        return {"jsonrpc": "2.0", "id": request_id, "result": {}}
    if method == "tools/list":
        return {"jsonrpc": "2.0", "id": request_id, "result": {"tools": server.tool_definitions()}}
    if method == "tools/call":
        name = params.get("name")
        arguments = params.get("arguments", {})
        if not isinstance(name, str):
            return {"jsonrpc": "2.0", "id": request_id, "error": {"code": -32602, "message": "missing tool name"}}
        try:
            value = server.call_tool(name, arguments)
            return {"jsonrpc": "2.0", "id": request_id, "result": _tool_result(value)}
        except KeyError as exc:
            return {
                "jsonrpc": "2.0",
                "id": request_id,
                "error": {"code": -32602, "message": str(exc).strip("'")},
            }
        except Exception as exc:
            return {
                "jsonrpc": "2.0",
                "id": request_id,
                "result": _tool_result({"error": f"{type(exc).__name__}: {exc}"}, error=True),
            }
    return {
        "jsonrpc": "2.0",
        "id": request_id,
        "error": {"code": -32601, "message": f"method not found: {method}"},
    }


def serve(
    *,
    journal: Any = "jackline.db",
    datasets: Iterable[str | Path] | None = None,
    annotations: str | Path | None = None,
    eval_reports: Iterable[str | Path] | None = None,
    stdin: TextIO | None = None,
    stdout: TextIO | None = None,
) -> None:
    """Serve MCP over newline-delimited JSON-RPC until stdin closes."""
    server = JacklineMcp(
        journal=journal,
        datasets=datasets,
        annotations=annotations,
        eval_reports=eval_reports,
    )
    inp = stdin or sys.stdin
    out = stdout or sys.stdout
    for line in inp:
        line = line.strip()
        if not line:
            continue
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            response = {"jsonrpc": "2.0", "id": None, "error": {"code": -32700, "message": "parse error"}}
        else:
            if not isinstance(message, dict):
                response = {"jsonrpc": "2.0", "id": None, "error": {"code": -32600, "message": "invalid request"}}
            else:
                response = handle(server, message)
        if response is not None:
            out.write(json.dumps(response, ensure_ascii=False, default=str) + "\n")
            out.flush()
