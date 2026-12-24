"""Postmortem reports over a recorded run: journal, traces, annotations.

A postmortem uses the same policy/budget/journal/telemetry line as local
development and production enforcement. It turns one run into a compact
incident review: outcome, spend, policy refusals and approvals, tool effects,
trace spans, human annotations, optional baseline changes and suggested next
steps. It never executes the agent or calls a model.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
from typing import Any

from . import annotations as _annotations
from . import journal as _journal
from .errors import JournalTampered

__all__ = ["report"]


def _load_spans(path: str | Path | None) -> list[dict[str, Any]]:
    if path is None:
        value = os.environ.get("JACKLINE_TRACE_FILE")
        if not value:
            return []
        path = value
    file = Path(path)
    if not file.is_file():
        return []
    out: list[dict[str, Any]] = []
    for line in file.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            item = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(item, dict) and item.get("span_id"):
            out.append(item)
    return out


def _identity(entry: dict[str, Any]) -> str:
    if entry.get("kind") == "refused":
        ident = entry.get("identity") or {}
    else:
        ident = entry.get("identity") or {}
    if isinstance(ident, dict) and ident.get("task_path") is not None:
        return f"{ident.get('task_path')}#{ident.get('seq')}"
    return str(entry.get("identity") or "")


def _cost_usd(spent: Any) -> float:
    if not isinstance(spent, dict):
        return 0.0
    micros = spent.get("usd_micros")
    if isinstance(micros, (int, float)):
        return micros / 1_000_000.0
    usd = spent.get("usd")
    return float(usd) if isinstance(usd, (int, float)) else 0.0


def _entry_timeline(entries: list[dict[str, Any]]) -> tuple[list[dict[str, Any]], dict[str, int]]:
    results = {e.get("effect_id"): e for e in entries if e.get("kind") == "result"}
    timeline: list[dict[str, Any]] = []
    counts = {
        "effects": 0,
        "llm_calls": 0,
        "tool_calls": 0,
        "refusals": 0,
        "approvals_requested": 0,
        "approvals_approved": 0,
        "approvals_denied": 0,
        "errors": 0,
        "mocked": 0,
    }
    for entry in entries:
        kind = entry.get("kind")
        if kind == "intent":
            counts["effects"] += 1
            target_kind = str(entry.get("effect_kind") or "")
            if target_kind == "llm":
                counts["llm_calls"] += 1
            elif target_kind == "tool":
                counts["tool_calls"] += 1
            if entry.get("mocked"):
                counts["mocked"] += 1
            result = results.get(entry.get("effect_id")) or {}
            outcome = result.get("outcome") if isinstance(result.get("outcome"), dict) else {}
            status = str(outcome.get("status") or ("pending" if not result else "unknown"))
            if status not in ("ok",):
                counts["errors"] += 1
            call_label = entry.get("call_label") or {}
            timeline.append(
                {
                    "entry": "call",
                    "identity": _identity(entry),
                    "effect_kind": target_kind,
                    "target": entry.get("target"),
                    "effect_class": entry.get("effect_class"),
                    "args": entry.get("args"),
                    "mocked": bool(entry.get("mocked")),
                    "status": status,
                    "value": outcome.get("value"),
                    "error": outcome.get("error") or outcome.get("message"),
                    "cost": result.get("cost") or entry.get("cost_bound"),
                    "overshoot": bool(result.get("overshoot")),
                    "oversized": bool(result.get("oversized")),
                    "untrusted_context": (call_label.get("integrity") != "trusted") if call_label else None,
                    "labels": (result.get("labels") or {}).get("base")
                    if isinstance(result.get("labels"), dict)
                    else None,
                }
            )
        elif kind == "refused":
            counts["refusals"] += 1
            refusal = entry.get("refusal") if isinstance(entry.get("refusal"), dict) else entry
            timeline.append(
                {
                    "entry": "refused",
                    "identity": _identity(entry),
                    "effect_kind": entry.get("effect_kind"),
                    "target": entry.get("target"),
                    "args": entry.get("args"),
                    "code": refusal.get("code"),
                    "message": refusal.get("message") or refusal.get("why"),
                    "findings": refusal.get("findings") or entry.get("findings") or [],
                }
            )
        elif kind == "approval_requested":
            counts["approvals_requested"] += 1
            timeline.append(
                {
                    "entry": "approval_requested",
                    "identity": _identity(entry),
                    "target": entry.get("target"),
                    "reason": entry.get("reason"),
                    "request_id": entry.get("id") or entry.get("request_id"),
                }
            )
        elif kind == "approval_decided":
            approved = bool(entry.get("approved"))
            counts["approvals_approved" if approved else "approvals_denied"] += 1
            timeline.append(
                {
                    "entry": "approval_decided",
                    "identity": _identity(entry),
                    "target": entry.get("target"),
                    "approved": approved,
                    "by": entry.get("by"),
                    "reason": entry.get("reason"),
                }
            )
        elif kind == "run_ended":
            timeline.append(
                {
                    "entry": "run_ended",
                    "status": entry.get("status"),
                    "error": entry.get("error"),
                    "spent": entry.get("spent"),
                }
            )
    return timeline, counts


def _trace_summary(spans: list[dict[str, Any]], run_id: str) -> dict[str, Any]:
    matching = [s for s in spans if s.get("run_id") == run_id]
    by_trace: dict[str, list[dict[str, Any]]] = {}
    for span in matching:
        by_trace.setdefault(str(span.get("trace_id") or "unknown"), []).append(span)
    traces = []
    for trace_id, items in by_trace.items():
        items.sort(key=lambda s: (s.get("start_ms") or 0, s.get("end_ms") or 0))
        starts = [s.get("start_ms") for s in items if isinstance(s.get("start_ms"), (int, float))]
        ends = [s.get("end_ms") for s in items if isinstance(s.get("end_ms"), (int, float))]
        traces.append(
            {
                "trace_id": trace_id,
                "name": next((s.get("name") for s in items if not s.get("parent_span_id")), items[0].get("name")),
                "span_count": len(items),
                "duration_ms": max(0, int(max(ends) - min(starts))) if starts and ends else None,
                "has_error": any(s.get("status") == "ERROR" for s in items),
                "kinds": sorted({str(s.get("kind") or "CHAIN") for s in items}),
                "spans": [
                    {
                        "span_id": s.get("span_id"),
                        "parent_span_id": s.get("parent_span_id"),
                        "name": s.get("name"),
                        "kind": s.get("kind"),
                        "status": s.get("status"),
                        "error": s.get("error"),
                        "duration_ms": s.get("duration_ms"),
                        "input": s.get("input"),
                        "output": s.get("output"),
                        "attributes": s.get("attributes"),
                    }
                    for s in items
                ],
            }
        )
    return {
        "matching_spans": len(matching),
        "traces": traces,
        "errors": sum(1 for s in matching if s.get("status") == "ERROR"),
    }


def _baseline_change(
    baseline_run: str,
    journal: Any,
    current_entries: list[dict[str, Any]],
) -> dict[str, Any] | None:
    try:
        base_entries = _journal.entries(baseline_run, journal=journal)
    except Exception as exc:
        return {"run_id": baseline_run, "error": f"{type(exc).__name__}: {exc}"}

    def summary(entries: list[dict[str, Any]]) -> dict[str, Any]:
        ended = [e for e in entries if e.get("kind") == "run_ended"]
        return {
            "status": ended[-1].get("status") if ended else "running",
            "spent": ended[-1].get("spent") if ended else {},
            "tools": [e.get("target") for e in entries if e.get("kind") == "intent" and e.get("effect_kind") == "tool"],
            "refusals": sum(1 for e in entries if e.get("kind") == "refused"),
            "effects": sum(1 for e in entries if e.get("kind") == "intent"),
        }

    before = summary(base_entries)
    after = summary(current_entries)
    changes = []
    for field in ("status", "refusals", "effects"):
        if before[field] != after[field]:
            changes.append({"field": field, "before": before[field], "after": after[field]})
    if before["tools"] != after["tools"]:
        changes.append({"field": "tools", "before": before["tools"], "after": after["tools"]})
    if _cost_usd(before["spent"]) != _cost_usd(after["spent"]):
        changes.append({"field": "spent_usd", "before": _cost_usd(before["spent"]), "after": _cost_usd(after["spent"])})
    return {"run_id": baseline_run, "before": before, "after": after, "changes": changes}


def report(
    run_id: str,
    *,
    journal: Any = "jackline.db",
    traces: str | Path | None = None,
    annotations: str | Path | None = None,
    baseline: str | None = None,
) -> dict[str, Any]:
    """Build a local postmortem report for ``run_id`` without executing anything.

    Reads journal entries, optional trace JSONL spans, local annotations
    (defaulting to ``<journal>.annotations.jsonl`` when the journal is a path),
    and an optional baseline run for comparison. Returns plain JSON data.
    """
    tampered: str | None = None
    entries: list[dict[str, Any]] = []
    try:
        entries = _journal.entries(run_id, journal=journal)
    except JournalTampered as exc:
        tampered = f"{type(exc).__name__}: {exc}"

    started = entries[0] if entries else {}
    started_at = started.get("started_at_ms") if started.get("kind") == "run_started" else None
    ended = [e for e in entries if e.get("kind") == "run_ended"]
    status = ended[-1].get("status") if ended else ("tampered" if tampered else "running")
    error = ended[-1].get("error") if ended else tampered
    spent = ended[-1].get("spent") if ended and isinstance(ended[-1].get("spent"), dict) else {}
    output = ended[-1].get("output") if ended else None
    timeline, counts = _entry_timeline(entries)

    trace_data = _trace_summary(_load_spans(traces), run_id)
    if trace_data["traces"]:
        starts = [t for t in trace_data["traces"] if t.get("duration_ms") is not None]
        if starts:
            trace_data["duration_ms"] = max(int(t["duration_ms"] or 0) for t in starts)

    ann_path = Path(annotations) if annotations else None
    if ann_path is None and isinstance(journal, (str, Path)):
        ann_path = _annotations.default_path(journal)
    rows = _annotations.all(ann_path, run_id=run_id) if ann_path is not None else []

    findings: list[str] = []
    if tampered:
        findings.append(f"journal verification failed: {tampered}")
    if status not in ("completed",):
        findings.append(f"run status is `{status}`" + (f": {error}" if error else ""))
    if counts["refusals"]:
        findings.append(f"{counts['refusals']} call(s) were refused by policy, budget or permissions")
    if counts["approvals_denied"]:
        findings.append(f"{counts['approvals_denied']} approval request(s) were denied")
    if counts["errors"]:
        findings.append(f"{counts['errors']} effect(s) ended with an error or non-ok outcome")
    for item in timeline:
        if item.get("entry") == "call" and item.get("untrusted_context") and item.get("effect_class") == "irreversible":
            findings.append(
                f"irreversible call {item.get('identity')} {item.get('target')} ran from an untrusted context"
            )
        if item.get("entry") == "call" and item.get("overshoot"):
            findings.append(f"call {item.get('identity')} {item.get('target')} overshot its reserved cost bound")
        if item.get("entry") == "refused" and item.get("code"):
            findings.append(
                f"refused {item.get('identity')} {item.get('target')}: {item.get('code')}"
                + (f" ({item.get('message')})" if item.get("message") else "")
            )
    if trace_data["errors"]:
        findings.append(f"{trace_data['errors']} trace span(s) have ERROR status")
    if rows:
        findings.append(f"{len(rows)} annotation(s) recorded: " + ", ".join(str(r.get("label")) for r in rows[:6]))
    else:
        findings.append("no human annotation recorded for this run")

    suggestions: list[str] = []
    if not rows:
        suggestions.append(
            f"jackline --journal {journal} annotate {run_id} --label needs-review --note '<what happened>'"
        )
    if status != "completed" or counts["refusals"]:
        suggestions.append(f"jackline --journal {journal} snapshot {run_id} -o fixture.journal")
        suggestions.append(
            f"jackline --journal {journal} annotations --promote eval-cases.json  "
            "# after annotating a positive or expect:* case"
        )
    if started.get("kind") == "run_started" and started.get("policy"):
        suggestions.append(
            "jackline policy simulate --policy candidate.toml --since 7d  # test a policy change against history"
        )
    if trace_data["traces"]:
        suggestions.append("jackline ui --journal <journal> --traces <traces>  # inspect timeline/dialogue/compare")

    baseline_data = _baseline_change(baseline, journal, entries) if baseline else None
    budget_limits = (
        (started.get("budget") or {}).get("limits") if isinstance(started.get("budget"), dict) else None
    ) or {}
    return {
        "run_id": run_id,
        "status": status,
        "error": error,
        "tampered": tampered is not None,
        "started_at_ms": started_at,
        "duration_ms": trace_data.get("duration_ms"),
        "output": output,
        "spent": spent,
        "spent_usd": _cost_usd(spent),
        "counts": counts,
        "policy_rules": len((started.get("policy") or {}).get("rules", []))
        if isinstance(started.get("policy"), dict)
        else 0,
        "budget_limits": budget_limits,
        "allowed_tools": started.get("allowed_tools"),
        "timeline": timeline,
        "traces": trace_data,
        "annotations": rows,
        "findings": findings,
        "suggestions": suggestions,
        "baseline": baseline_data,
    }


def render_text(report_data: dict[str, Any]) -> str:
    """Human-readable postmortem summary for the CLI."""
    o = report_data
    counts = o.get("counts") or {}
    lines = [
        f"POSTMORTEM {o.get('run_id')} — {o.get('status')}",
        f"  effects: {counts.get('effects', 0)} (tools {counts.get('tool_calls', 0)}, llm {counts.get('llm_calls', 0)})"
        f"  refusals: {counts.get('refusals', 0)}"
        f"  approvals: {counts.get('approvals_approved', 0)} approved / {counts.get('approvals_denied', 0)} denied"
        f"  errors: {counts.get('errors', 0)}",
        f"  spend: ${o.get('spent_usd', 0):.6f}  tokens: {o.get('spent', {}).get('input_tokens', 0) or 0} in"
        f" / {o.get('spent', {}).get('output_tokens', 0) or 0} out  steps: {o.get('spent', {}).get('steps', 0) or 0}",
    ]
    traces = o.get("traces") or {}
    if traces.get("matching_spans"):
        lines.append(
            f"  traces: {len(traces.get('traces', []))} trace(s) / {traces.get('matching_spans')} span(s),"
            f" {traces.get('errors', 0)} error(s)"
        )
    if o.get("error"):
        lines.append(f"  error: {o['error']}")
    if o.get("output") is not None:
        text = o["output"] if isinstance(o["output"], str) else json.dumps(o["output"], ensure_ascii=False, default=str)
        lines.append(f"  output: {text[:180]}{'…' if len(text) > 180 else ''}")
    findings = o.get("findings") or []
    if findings:
        lines.append("  findings:")
        lines.extend(f"    - {f}" for f in findings)
    timeline = o.get("timeline") or []
    if timeline:
        lines.append("  timeline:")
        for item in timeline:
            entry = item.get("entry")
            if entry == "call":
                label = ""
                if item.get("untrusted_context"):
                    label += ", untrusted context"
                if item.get("mock") or item.get("mocked"):
                    label += ", mocked"
                value = ""
                if item.get("error"):
                    value = f" — {str(item.get('error'))[:120]}"
                elif item.get("value") is not None:
                    text = (
                        item["value"]
                        if isinstance(item["value"], str)
                        else json.dumps(item["value"], ensure_ascii=False, default=str)
                    )
                    value = f" -> {text[:100]}"
                lines.append(
                    f"    {item.get('identity')} {item.get('effect_kind')} {item.get('target')}"
                    f" [{item.get('effect_class')}{label}] {item.get('status')}{value}"
                )
            elif entry == "refused":
                lines.append(
                    f"    {item.get('identity')} REFUSED {item.get('target')} [{item.get('code')}]"
                    + (f" — {str(item.get('message'))[:120]}" if item.get("message") else "")
                )
            elif entry == "approval_requested":
                lines.append(f"    {item.get('identity')} approval requested for {item.get('target')}")
            elif entry == "approval_decided":
                lines.append(
                    f"    {item.get('identity')} approval {'APPROVED' if item.get('approved') else 'DENIED'}"
                    f" by {item.get('by') or 'a person'}"
                )
            elif entry == "run_ended":
                lines.append(f"    run ended {item.get('status')}")
    baseline = o.get("baseline")
    if isinstance(baseline, dict) and not baseline.get("error"):
        changes = baseline.get("changes") or []
        if changes:
            lines.append(f"  baseline {baseline.get('run_id')}:")
            for change in changes:
                lines.append(f"    {change['field']}: {change['before']} -> {change['after']}")
        else:
            lines.append(f"  baseline {baseline.get('run_id')}: no differences")
    annotations = o.get("annotations") or []
    if annotations:
        lines.append("  annotations:")
        for row in annotations[:10]:
            note = f" — {row.get('note')}" if row.get("note") else ""
            lines.append(f"    [{row.get('label')}] {row.get('author') or 'local'}{note}")
    suggestions = o.get("suggestions") or []
    if suggestions:
        lines.append("  next steps:")
        lines.extend(f"    - {s}" for s in suggestions)
    return "\n".join(lines)
