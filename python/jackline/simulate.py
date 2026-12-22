"""Counterfactual policy simulation over recorded journals.

Re-evaluates a candidate policy against the calls a journal already recorded,
without calling a model or a tool. Use it to answer the question a strict
default raises: *what would this policy have done to the work we actually ran?*

Exact for rules that depend on the call's context label:

- ``requires_trusted`` without ``args``
- ``approve_if_untrusted``

Journal format 1 records the context label of a call, but not the label of each
argument for calls that ran. Rules that need those labels
(``requires_trusted(args=...)``, ``no_flow``) are reported as skipped for those
calls rather than guessed. Calls refused in the recording are counted, but not
re-evaluated: their labels were not recorded either.

This is a prototype of the tuning loop, not a promise about a call that never
ran. It answers "what would the policy have decided about this recorded call",
not "what would the agent have done next".
"""

from __future__ import annotations

import time
from collections.abc import Iterable
from dataclasses import dataclass
from typing import Any

from . import journal as _journal
from .policy import Policy

__all__ = ["Unevaluable", "decide", "format_report", "simulate", "simulate_runs"]


class Unevaluable(Exception):
    """The journal doesn't carry what this rule needs to be re-evaluated."""


@dataclass(frozen=True)
class _Finding:
    rule: str
    why: str


@dataclass(frozen=True)
class _Decision:
    kind: str  # "allow" | "approval" | "refuse"
    findings: tuple[_Finding, ...] = ()


@dataclass(frozen=True)
class _Call:
    run_id: str
    identity: str
    tool: str
    call_label: dict[str, Any]
    arg_values: dict[str, Any]
    arg_labels: dict[str, dict[str, Any]] | None
    recorded: str  # "allowed" | "approval"


def _glob(pattern: str, text: str) -> bool:
    """``*`` matches any run of characters; everything else is literal.

    Deliberately the same language as the kernel: no ``?`` or ``[...]``.
    """
    p = t = 0
    star = -1
    match = 0
    while t < len(text):
        if p < len(pattern) and pattern[p] == text[t]:
            p += 1
            t += 1
        elif p < len(pattern) and pattern[p] == "*":
            star = p
            match = t
            p += 1
        elif star != -1:
            p = star + 1
            match += 1
            t = match
        else:
            return False
    while p < len(pattern) and pattern[p] == "*":
        p += 1
    return p == len(pattern)


def _matches(patterns: Iterable[str], text: str) -> bool:
    return any(_glob(pattern, text) for pattern in patterns)


def _trusted(label: dict[str, Any] | None) -> bool:
    return (label or {}).get("integrity") == "trusted"


def _accepted(label: dict[str, Any] | None, allow_typed: bool) -> bool:
    integrity = (label or {}).get("integrity")
    return integrity == "trusted" or (allow_typed and integrity == "untrusted_typed")


def _readers_allow(label: dict[str, Any], principal: str) -> bool:
    readers = (label or {}).get("readers") or {}
    if readers.get("kind") == "public":
        return True
    return principal in (readers.get("principals") or [])


def _describe(rule: dict[str, Any]) -> str:
    kind = rule.get("rule")
    if kind == "requires_trusted":
        tools = ", ".join(rule.get("tools") or [])
        args = rule.get("args")
        tail = ", otherwise=approve" if rule.get("otherwise") == "approve" else ""
        if rule.get("allow_untrusted_typed"):
            tail += ", allow_untrusted_typed"
        if args is None:
            return f"requires_trusted({tools}{tail})"
        return f"requires_trusted({tools}, args=[{', '.join(args)}]{tail})"
    if kind == "no_flow":
        into = ", ".join(rule.get("into") or [])
        destination = rule.get("destination_arg")
        tail = f", unless `{destination}` is a reader" if destination else ""
        return f"no_flow(tags={rule.get('tags')}, into=[{into}]{tail})"
    if kind == "approve_if_untrusted":
        return f"approve_if_untrusted({', '.join(rule.get('tools') or [])})"
    return str(kind)


def decide(
    rules: Iterable[dict[str, Any]],
    tool: str,
    call_label: dict[str, Any],
    arg_values: dict[str, Any],
    arg_labels: dict[str, dict[str, Any]] | None = None,
) -> _Decision:
    """Evaluate the three policy rules against one recorded call.

    Mirrors ``jackline_policy::Policy::decide``: every rule is evaluated and the
    strictest outcome wins. Raises :class:`Unevaluable` if a rule that applies
    needs an argument label the journal doesn't have.
    """
    refuse: list[_Finding] = []
    approve: list[_Finding] = []
    arg_names = list(arg_values)

    for rule in rules:
        kind = rule.get("rule")
        described = _describe(rule)

        if kind == "requires_trusted":
            if not _matches(rule.get("tools") or [], tool):
                continue
            allow_typed = bool(rule.get("allow_untrusted_typed"))
            names = rule.get("args")
            if names is None:
                if not _accepted(call_label, allow_typed):
                    why = f"the decision to call `{tool}` was made in an untrusted context ({_label_text(call_label)})"
                    (refuse if rule.get("otherwise") != "approve" else approve).append(_Finding(described, why))
                continue
            for name in names:
                if name not in arg_names:
                    continue
                if arg_labels is None or name not in arg_labels:
                    raise Unevaluable(f"needs the label of `{name}` for `{described}`")
                if not _accepted(arg_labels[name], allow_typed):
                    why = f"argument `{name}` is untrusted ({_label_text(arg_labels[name])})"
                    (refuse if rule.get("otherwise") != "approve" else approve).append(_Finding(described, why))

        elif kind == "no_flow":
            if arg_labels is None:
                # Only unevaluable if a selector actually matches an argument.
                for name in arg_names:
                    if _matches(rule.get("into") or [], f"{tool}.{name}"):
                        raise Unevaluable(f"needs the label of `{name}` for `{described}`")
                continue
            destination_arg = rule.get("destination_arg")
            destination = arg_values.get(destination_arg) if destination_arg else None
            for name in arg_names:
                selector = f"{tool}.{name}"
                if not _matches(rule.get("into") or [], selector):
                    continue
                if name not in arg_labels:
                    raise Unevaluable(f"needs the label of `{name}` for `{described}`")
                label = arg_labels[name]
                for tag in label.get("tags") or []:
                    if not _glob(str(rule.get("tags")), tag):
                        continue
                    allowed = isinstance(destination, str) and _readers_allow(label, destination)
                    if not allowed:
                        where = f" for `{destination}`" if isinstance(destination, str) else ""
                        why = (
                            f"argument `{name}` carries `{tag}` data ({_label_text(label)}), "
                            f"which may not flow into `{selector}`{where}"
                        )
                        refuse.append(_Finding(described, why))

        elif kind == "approve_if_untrusted":
            if _matches(rule.get("tools") or [], tool) and not _trusted(call_label):
                why = f"`{tool}` was called in an untrusted context ({_label_text(call_label)})"
                approve.append(_Finding(described, why))

        else:
            raise ValueError(f"unknown policy rule `{kind}`")

    if refuse:
        return _Decision("refuse", tuple(refuse))
    if approve:
        return _Decision("approval", tuple(approve))
    return _Decision("allow")


def _label_text(label: dict[str, Any] | None) -> str:
    """A short, readable label for a finding, close to the kernel's wording."""
    label = label or {}
    parts = [str(label.get("integrity") or "unknown")]
    readers = label.get("readers") or {}
    if readers.get("kind") == "only":
        principals = readers.get("principals") or []
        parts.append("readers: " + (", ".join(principals) if principals else "nobody"))
    tags = label.get("tags") or []
    if tags:
        parts.append("tags: " + ", ".join(tags))
    sources = label.get("sources") or []
    parts.append("from " + (", ".join(sources) if sources else "the host"))
    return ", ".join(parts)


def _identity(entry: dict[str, Any]) -> str:
    identity = entry.get("identity")
    if not isinstance(identity, dict):
        return ""
    return f"{identity.get('task_path')}#{identity.get('seq')}"


def _is_gateway_call(entry: dict[str, Any]) -> bool:
    return entry.get("kind") == "intent" and entry.get("effect_kind") == "gateway_call"


def _calls(run_id: str, entries: list[dict[str, Any]]) -> list[_Call]:
    approvals = {_identity(e) for e in entries if e.get("kind") == "approval_requested"}
    calls: list[_Call] = []
    for entry in entries:
        if entry.get("kind") != "intent" or entry.get("effect_kind") != "tool":
            continue
        identity = _identity(entry)
        call_label = entry.get("call_label")
        if not isinstance(call_label, dict):
            continue
        args = entry.get("args")
        arg_values = args if isinstance(args, dict) else {}
        arg_labels = entry.get("arg_labels")
        calls.append(
            _Call(
                run_id=run_id,
                identity=identity,
                tool=str(entry.get("target") or ""),
                call_label=call_label,
                arg_values=arg_values,
                arg_labels=arg_labels if isinstance(arg_labels, dict) else None,
                recorded="approval" if identity in approvals else "allowed",
            )
        )
    return calls


def _rules(policy: Policy | dict[str, Any] | Iterable[dict[str, Any]]) -> list[dict[str, Any]]:
    if isinstance(policy, Policy):
        return list(policy.rules)
    if isinstance(policy, dict):
        return list(policy.get("rules") or [])
    return list(policy)


def _reproduces(recorded: str, decided: _Decision) -> bool:
    if recorded == "allowed":
        return decided.kind == "allow"
    if recorded == "approval":
        # A code-requested approval can be Allow at the policy layer; both are
        # consistent with an Intent that followed an approval request.
        return decided.kind in ("allow", "approval")
    return False


def simulate_runs(
    policy: Policy | dict[str, Any] | Iterable[dict[str, Any]],
    runs: Iterable[tuple[str, list[dict[str, Any]]]],
    since_ms: int | None = None,
) -> dict[str, Any]:
    """Simulate a policy over ``(run_id, entries)`` pairs.

    Split out from :func:`simulate` so it can be tested without a journal file.
    """
    candidate_rules = _rules(policy)

    cutoff = None if since_ms is None else int(time.time() * 1000) - since_ms
    runs_total = runs_blocked = runs_need_human = runs_with_refusals = 0
    skipped_gateway_runs = 0
    calls_total = evaluated = 0
    candidate = {"allow": 0, "approval": 0, "refuse": 0}
    skipped: dict[str, int] = {}
    reproduced = mismatched = repro_unevaluable = 0
    reasons: dict[str, dict[str, Any]] = {}

    for run_id, entries in runs:
        if not entries:
            continue
        started = entries[0].get("started_at_ms")
        if cutoff is not None and (started is None or started < cutoff):
            continue
        if any(_is_gateway_call(e) for e in entries):
            skipped_gateway_runs += 1
            continue

        runs_total += 1
        recorded_rules = list(((entries[0].get("policy") or {}).get("rules")) or [])
        calls = _calls(run_id, entries)
        refusals = sum(1 for e in entries if e.get("kind") == "refused" and e.get("effect_kind") == "tool")
        if refusals:
            runs_with_refusals += 1

        blocked = needs_human = False
        for call in calls:
            calls_total += 1
            try:
                decided = decide(candidate_rules, call.tool, call.call_label, call.arg_values, call.arg_labels)
            except Unevaluable as exc:
                skipped[str(exc)] = skipped.get(str(exc), 0) + 1
                continue

            evaluated += 1
            candidate[decided.kind] += 1
            if decided.kind == "refuse":
                blocked = True
            elif decided.kind == "approval":
                needs_human = True
            for finding in decided.findings:
                if finding.rule not in reasons:
                    reasons[finding.rule] = {"rule": finding.rule, "why": finding.why, "count": 0}
                reasons[finding.rule]["count"] += 1

            try:
                recorded_decision = decide(recorded_rules, call.tool, call.call_label, call.arg_values, call.arg_labels)
            except Unevaluable:
                repro_unevaluable += 1
            else:
                if _reproduces(call.recorded, recorded_decision):
                    reproduced += 1
                else:
                    mismatched += 1

        if blocked:
            runs_blocked += 1
        elif needs_human:
            runs_need_human += 1

    return {
        "policy_rules": len(candidate_rules),
        "runs": runs_total,
        "skipped_gateway_runs": skipped_gateway_runs,
        "runs_blocked": runs_blocked,
        "runs_need_human": runs_need_human,
        "runs_complete": runs_total - runs_blocked - runs_need_human,
        "runs_with_recorded_refusals": runs_with_refusals,
        "calls": calls_total,
        "evaluated": evaluated,
        "skipped": dict(sorted(skipped.items(), key=lambda kv: -kv[1])),
        "candidate": candidate,
        "recorded_policy": {
            "reproduced": reproduced,
            "mismatched": mismatched,
            "unevaluable": repro_unevaluable,
        },
        "top_reasons": sorted(reasons.values(), key=lambda item: -item["count"])[:8],
    }


def simulate(
    policy: Policy | dict[str, Any] | Iterable[dict[str, Any]],
    journal: Any = "jackline.db",
    since_ms: int | None = None,
) -> dict[str, Any]:
    """Simulate ``policy`` against every run in ``journal``.

    ``journal`` is a path or the object returned by ``jl.journal.memory()``.
    """
    runs = ((run_id, _journal.entries(run_id, journal=journal)) for run_id in _journal.runs(journal=journal))
    return simulate_runs(policy, runs, since_ms=since_ms)


def _percent(part: int, whole: int) -> str:
    return f"{(part / whole * 100):.1f}%" if whole else "—"


def format_report(out: dict[str, Any]) -> str:
    """Human-readable text for :func:`simulate`'s result."""
    gateway = out.get("skipped_gateway_runs", 0)
    if not out["runs"]:
        if gateway:
            return f"No library runs matched (skipped {gateway} gateway runs; gateway calls aren't library tool calls)."
        return "No runs matched."

    lines = [
        f"Policy {out['policy_rules']} rules · {out['runs']} runs · {out['calls']} tool calls",
        "",
        f"Evaluated {out['evaluated']} calls ({_percent(out['evaluated'], out['calls'])})",
    ]
    if out["skipped"]:
        lines.append(f"Skipped {sum(out['skipped'].values())} calls:")
        for reason, count in out["skipped"].items():
            lines.append(f"  {count:>5}  {reason}")

    lines += [
        "",
        "Candidate decisions",
        f"  allow      {out['candidate']['allow']:>6}  {_percent(out['candidate']['allow'], out['evaluated'])}",
        f"  approval   {out['candidate']['approval']:>6}  {_percent(out['candidate']['approval'], out['evaluated'])}",
        f"  refuse     {out['candidate']['refuse']:>6}  {_percent(out['candidate']['refuse'], out['evaluated'])}",
        "",
        "Runs",
        f"  complete under candidate    {out['runs_complete']} / {out['runs']}",
        f"  blocked by a new refusal    {out['runs_blocked']}",
        f"  would need a human          {out['runs_need_human']}",
    ]
    if out["runs_with_recorded_refusals"]:
        lines.append(f"  had refusals in the recording {out['runs_with_recorded_refusals']} (not re-evaluated)")
    if gateway:
        lines.append(f"Skipped {gateway} gateway runs (gateway calls aren't library tool calls)")

    recorded = out["recorded_policy"]
    if recorded["reproduced"] or recorded["mismatched"]:
        total = recorded["reproduced"] + recorded["mismatched"]
        lines += ["", f"Recorded policy reproduced {recorded['reproduced']}/{total} evaluated calls"]
        if recorded["mismatched"]:
            lines.append(f"  {recorded['mismatched']} mismatched — the journal may be older than the policy")

    if out["top_reasons"]:
        lines += ["", "Top reasons"]
        for item in out["top_reasons"]:
            why = item["why"]
            if len(why) > 120:
                why = why[:119] + "…"
            lines.append(f"  {item['count']:>5}  {item['rule']}")
            lines.append(f"         {why}")

    lines += [
        "",
        "Covers calls that ran. Calls refused in the recording are counted but not",
        "re-evaluated, and argument-level rules are skipped unless the journal records",
        "each argument's label.",
    ]
    return "\n".join(lines)
