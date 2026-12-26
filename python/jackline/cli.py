"""The ``jackline`` command line.

    jackline runs                    list runs in a journal
    jackline show RUN                a run's timeline
    jackline explain RUN CALL        why a call was allowed or refused (CALL like root#3)
    jackline diff RUN_A RUN_B        compare two runs effect by effect
    jackline replay module:agent RUN replay a run offline; exit 1 on divergence
    jackline verify module:agent     replay every finished run; for CI
    jackline policy simulate         re-evaluate a candidate policy over recorded calls
    jackline online-evals            watch a journal and run sampled online eval guardrails
    jackline gate                    turnkey CI gate: evals, judge calibration and policy simulation
    jackline dev                     start the gateway and local DevTools together
    jackline init                    scaffold jackline.toml, .env.example and a DevTools page
    jackline incident RUN            postmortem + annotation + dataset promotion + policy simulation
    jackline playground RUN --agent module:function
                                      re-run with edited prompt/model under budget
    jackline sandbox init DIR         generate a hardened gateway + agent compose sandbox
    jackline postmortem RUN           analyse a recorded run: timeline, traces, annotations
    jackline snapshot RUN --until CALL -o OUT
                                      cut a run into a test fixture journal
    jackline ui [--port 8011]         local trace and journal devtools UI
    jackline annotate RUN --label L   add quality feedback to a run or span
    jackline check PATH...           best-effort lint for agent code

Every command takes ``--journal`` (default ``jackline.db``) and ``--json``.
"""

from __future__ import annotations

import argparse
import ast
import asyncio
import importlib
import json
import os
import sys
import time
from pathlib import Path
from typing import Any

from . import journal as _journal
from ._run import _open
from ._run import replay as _replay
from .errors import Divergence, JacklineError

# ---------------------------------------------------------------- helpers


def evals_builtin_names() -> list[str]:
    from . import evals

    return list(evals.BUILTIN_RUBRICS)


def _safe_symbol(symbol: str, fallback: str) -> str:
    encoding = getattr(sys.stdout, "encoding", None) or "utf-8"
    try:
        symbol.encode(encoding)
        return symbol
    except (UnicodeEncodeError, LookupError):
        return fallback


_OK = _safe_symbol("✅", "[ok]")
_FAIL = _safe_symbol("❌", "[FAIL]")
_ARROW = _safe_symbol("→", "->")
_DASH = _safe_symbol("—", "-")


def _emit(data: Any, as_json: bool, render) -> None:
    if as_json:
        print(json.dumps(data, indent=2, ensure_ascii=False, default=str))
    else:
        render(data)


def _short(v: Any, n: int = 70) -> str:
    s = json.dumps(v, ensure_ascii=False) if not isinstance(v, str) else v
    return s if len(s) <= n else s[: n - 1] + "…"


def _identity(e: dict[str, Any]) -> str:
    i = e.get("identity")
    return f"{i['task_path']}#{i['seq']}" if isinstance(i, dict) else ""


def _usd(micros: int | None) -> str:
    return _DASH if micros is None else f"${micros / 1e6:.4f}"


def _is_gateway_call(e: dict[str, Any]) -> bool:
    return e.get("kind") == "intent" and e.get("effect_kind") == "gateway_call"


def _summary(run_id: str, entries: list[dict[str, Any]]) -> dict[str, Any]:
    if any(_is_gateway_call(e) for e in entries):
        spent = sum((e.get("cost") or {}).get("usd_micros") or 0 for e in entries if e.get("kind") == "result")
        refusals = sum(
            1
            for e in entries
            if _is_gateway_call(e) and str((e.get("args") or {}).get("verdict") or "").startswith("refused")
        )
        return {
            "run_id": run_id,
            "status": "gateway",
            "effects": sum(1 for e in entries if _is_gateway_call(e)),
            "refusals": refusals,
            "approvals": 0,
            "spent_usd_micros": spent,
            "started_at_ms": entries[0].get("started_at_ms"),
        }
    ended = [e for e in entries if e["kind"] == "run_ended"]
    resumed_after = entries and entries[-1]["kind"] == "resumed"
    status = ended[-1]["status"] if ended and not resumed_after else ("crashed or running" if not ended else "resumed")
    spent = ended[-1].get("spent", {}).get("usd_micros") if ended else None
    return {
        "run_id": run_id,
        "status": status,
        "effects": sum(1 for e in entries if e["kind"] == "intent"),
        "refusals": sum(1 for e in entries if e["kind"] == "refused"),
        "approvals": sum(1 for e in entries if e["kind"] == "approval_requested"),
        "spent_usd_micros": spent,
        "started_at_ms": entries[0].get("started_at_ms"),
    }


class _UsageError(Exception):
    """A bad command line: printed as one line, exit code 2."""


def _load_agent(spec: str):
    if ":" not in spec:
        raise _UsageError(f"agent must be given as module:function, e.g. myapp.agents:support (got `{spec}`)")
    module, attr = spec.split(":", 1)
    sys.path.insert(0, str(Path.cwd()))
    try:
        obj = importlib.import_module(module)
    except ImportError as exc:
        raise _UsageError(f"can't import `{module}`: {exc}") from None
    for part in attr.split("."):
        try:
            obj = getattr(obj, part)
        except AttributeError:
            raise _UsageError(f"`{module}` has no `{attr}`") from None
    if not callable(obj):
        raise _UsageError(f"`{spec}` isn't a function")
    return obj


def _load_model(spec: str):
    from ._run import Model

    if ":" not in spec:
        raise _UsageError(f"model must be given as module:attribute, e.g. myapp.models:cheap (got `{spec}`)")
    module, attr = spec.split(":", 1)
    sys.path.insert(0, str(Path.cwd()))
    try:
        mod = importlib.import_module(module)
    except ImportError as exc:
        raise _UsageError(f"can't import `{module}`: {exc}") from None
    try:
        obj = getattr(mod, attr)
    except AttributeError:
        raise _UsageError(f"`{module}` has no `{attr}`") from None
    if isinstance(obj, Model):
        return obj
    if callable(obj):
        try:
            made = obj()
        except Exception as exc:
            raise _UsageError(f"can't build model `{spec}`: {exc}") from None
        if isinstance(made, Model):
            return made
    raise _UsageError(f"`{spec}` is not a jackline.Model instance or zero-argument factory")


# ---------------------------------------------------------------- commands


def cmd_runs(args: argparse.Namespace) -> int:
    rows = [_summary(r, _journal.entries(r, journal=args.journal)) for r in _journal.runs(journal=args.journal)]

    def render(rows):
        if not rows:
            print("No runs in this journal.")
            return
        print(f"{'RUN':<28} {'STATUS':<20} {'CALLS':>5} {'REFUSED':>7} {'SPENT':>10}")
        for r in rows:
            print(
                f"{r['run_id']:<28} {r['status']:<20} {r['effects']:>5} {r['refusals']:>7} {_usd(r['spent_usd_micros']):>10}"
            )

    _emit(rows, args.json, render)
    return 0


def _describe(e: dict[str, Any]) -> str:
    k = e["kind"]
    if k == "run_started":
        inp = e.get("input") or {}
        if isinstance(inp, dict) and inp.get("gateway"):
            return f"gateway run started (scope {inp.get('scope')}, endpoint {inp.get('endpoint')})"
        lim = (e.get("budget") or {}).get("limits") or {}
        budget = ", ".join(f"{d}={v}" for d, v in lim.items() if v is not None) or "no budget"
        return f"started ({budget}; code {e.get('code_version') or _DASH})"
    if k == "intent":
        if e.get("effect_kind") == "gateway_call":
            a = e.get("args") or {}
            return (
                f"{_identity(e):<12} gateway {a.get('endpoint')} {a.get('model') or _DASH} "
                f"scope {a.get('scope')} verdict {a.get('verdict')} "
                f"reserved {_usd(a.get('reserved_micros'))}"
            )
        return f"{_identity(e):<12} {e['effect_kind']:<5} {e['target']}({_short(e['args'], 50)})  reserved {_usd(e['cost_bound']['usd_micros'])}"
    if k == "result":
        out = e["outcome"]
        val = out.get("value") if out["status"] == "ok" else None
        if isinstance(val, dict) and val.get("gateway_call"):
            return f"gateway call {e.get('effect_id')} {_ARROW} status {val.get('status')} cost {_usd(val.get('cost_micros'))}"
        what = (
            _short(out.get("value"), 50)
            if out["status"] == "ok"
            else f"error {out.get('error_type')}: {_short(out.get('message'), 40)}"
        )
        flag = "  ⚠ overshoot" if e.get("overshoot") else ""
        return f"effect {e['effect_id']:<5} {_ARROW} {what}  cost {_usd(e['cost']['usd_micros'])}{flag}"
    if k == "refused":
        return f"{_identity(e):<12} REFUSED {e['target']} [{e['refusal']['code']}] {e['refusal']['message'].splitlines()[0]}"
    if k == "approval_requested":
        return f"{_identity(e):<12} approval requested for {e['target']}"
    if k == "approval_decided":
        return f"{_identity(e):<12} {'approved' if e['approved'] else 'denied'} by {e.get('by') or _DASH}"
    if k == "in_doubt_resolved":
        return f"{_identity(e):<12} in-doubt call settled: {'it happened' if e['committed'] else 'it did not happen'} ({e.get('by') or _DASH})"
    if k == "reveal":
        return f"host read a value {_ARROW} context now includes [{e['label']['integrity']}, from {', '.join(e['label'].get('sources') or []) or _DASH}]"
    if k == "relabel":
        return f"{e['action']}: {e.get('reason', '')}"
    if k == "grant_issued":
        return f"capability {e['capability']} for {e['tool']}" + (
            f" (narrowed from {e['parent']})" if e.get("parent") is not None else ""
        )
    if k == "sub_run_started":
        return f"{_identity(e):<12} sub-run {e['account']} started"
    if k == "sub_run_ended":
        return f"sub-run {e['account']} ended, spent {_usd(e['spent']['usd_micros'])}"
    if k == "resumed":
        return f"resumed (code {e.get('code_version') or _DASH}{', CHANGED' if e.get('code_changed') else ''})"
    if k == "run_ended":
        return f"ended: {e['status']}, spent {_usd((e.get('spent') or {}).get('usd_micros'))}" + (
            f" {_DASH} {e['error']}" if e.get("error") else ""
        )
    return k


def cmd_show(args: argparse.Namespace) -> int:
    entries = _journal.entries(args.run, journal=args.journal)

    def render(entries):
        for e in entries:
            print(f"{e['seq']:>4}  {e['kind']:<19} {_describe(e)}")

    _emit(entries, args.json, render)
    return 0


def cmd_explain(args: argparse.Namespace) -> int:
    entries = _journal.entries(args.run, journal=args.journal)
    related = [e for e in entries if _identity(e) == args.call]
    effect_ids = {e["effect_id"] for e in related if e["kind"] == "intent"}
    related += [e for e in entries if e["kind"] == "result" and e["effect_id"] in effect_ids]
    related.sort(key=lambda e: e["seq"])
    if not related:
        print(
            f"No call {args.call} in run {args.run}. Calls look like root#3 or root/0/1#0; see `jackline show {args.run}`."
        )
        return 1

    def render(related):
        for e in related:
            print(f"#{e['seq']} {e['kind']}")
            if e["kind"] == "intent":
                if e.get("effect_kind") == "gateway_call":
                    a = e.get("args") or {}
                    print(
                        f"  gateway {a.get('endpoint')} {a.get('model') or _DASH}  scope={a.get('scope')}  verdict={a.get('verdict')}"
                    )
                    print(
                        f"  reserved: {_usd(a.get('reserved_micros'))}, input bound {a.get('input_bound')} tokens / output cap {a.get('output_cap')} tokens"
                    )
                else:
                    print(f"  {e['effect_kind']} {e['target']}  class={e['effect_class']}  key={e['idempotency_key']}")
                    print(f"  args: {_short(e['args'], 200)}")
                if e.get("call_label"):
                    cl = e["call_label"]
                    print(
                        f"  decided in context: {cl['integrity']}, from {', '.join(cl.get('sources') or []) or 'the host'}"
                    )
                print(
                    f"  reserved: {_usd(e['cost_bound']['usd_micros'])}, {e['cost_bound']['input_tokens']} in / {e['cost_bound']['output_tokens']} out tokens"
                )
            elif e["kind"] == "result":
                out = e.get("outcome") or {}
                val = out.get("value") if out.get("status") == "ok" else None
                if isinstance(val, dict) and val.get("gateway_call"):
                    print(f"  status: {val.get('status')}  cost: {_usd(val.get('cost_micros'))}")
                    if val.get("note"):
                        print(f"  note: {val['note']}")
                else:
                    labels = e.get("labels") or {}
                    base = labels.get("base") or {}
                    print(f"  outcome: {_short(e['outcome'], 200)}")
                    print(
                        f"  label: {base.get('integrity', _DASH)}, from {', '.join(base.get('sources') or []) or _DASH}"
                    )
                    print(f"  cost: {_usd(e['cost']['usd_micros'])}{'  (OVERSHOOT)' if e.get('overshoot') else ''}")
            elif e["kind"] == "refused":
                print("  " + e["refusal"]["message"].replace("\n", "\n  "))
            elif e["kind"] == "approval_requested":
                print("  " + e["summary"].rstrip().replace("\n", "\n  "))
            else:
                print(f"  {_describe(e)}")

    _emit(related, args.json, render)
    return 0


def _canon(v: Any) -> str:
    return json.dumps(v, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def _call_view(e: dict[str, Any], result: dict[str, Any] | None) -> dict[str, Any]:
    kind = e["kind"]
    view: dict[str, Any] = {
        "identity": _identity(e),
        "kind": "sub_run" if kind == "sub_run_started" else kind,
        "effect_kind": e.get("effect_kind") or ("spawn" if kind == "sub_run_started" else None),
        "target": "sub-run" if kind == "sub_run_started" else e.get("target"),
        "args": ((e.get("budget") or {}).get("limits") if kind == "sub_run_started" else e.get("args")),
        "digest": e.get("digest"),
        "effect_class": e.get("effect_class"),
        "call_label": e.get("call_label"),
        "cost_bound": e.get("cost_bound"),
        "outcome": None,
        "result_labels": None,
        "cost": None,
        "refusal": e.get("refusal"),
    }
    if result is not None:
        view["outcome"] = result.get("outcome")
        view["result_labels"] = result.get("labels")
        view["cost"] = result.get("cost")
    return view


def _calls(
    entries: list[dict[str, Any]],
) -> tuple[dict[str, dict[str, Any]], dict[str, dict[str, Any]]]:
    results = {e["effect_id"]: e for e in entries if e["kind"] == "result"}
    calls: dict[str, dict[str, Any]] = {}
    identities: dict[str, dict[str, Any]] = {}
    for e in entries:
        if e["kind"] not in ("intent", "refused", "sub_run_started"):
            continue
        identity = _identity(e)
        if not identity:
            continue
        result = results.get(e.get("effect_id")) if e["kind"] == "intent" else None
        calls[identity] = _call_view(e, result)
        identities[identity] = e["identity"]
    return calls, identities


def _ordered_calls(order_a: dict[str, dict[str, Any]], order_b: dict[str, dict[str, Any]]) -> list[str]:
    orders = {**order_a, **order_b}
    return sorted(
        orders,
        key=lambda i: (str(orders[i].get("task_path", "")), int(orders[i].get("seq", 0))),
    )


def _run_meta(entries: list[dict[str, Any]]) -> dict[str, Any]:
    started = next((e for e in entries if e["kind"] == "run_started"), {})
    ended = next((e for e in reversed(entries) if e["kind"] == "run_ended"), {})
    return {
        "status": _summary("", entries)["status"],
        "code_version": started.get("code_version"),
        "error": ended.get("error"),
        "output": ended.get("output"),
    }


def _format_outcome(o: Any) -> str:
    if not o:
        return "no result"
    if o.get("status") == "ok":
        return "ok " + _short(o.get("value"), 60)
    return f"{o.get('error_type') or 'error'}: {_short(o.get('message'), 50)}"


def _format_label(label: Any) -> str:
    if not label:
        return _DASH
    base = label.get("base") if isinstance(label.get("base"), dict) else label
    sources = ", ".join(base.get("sources") or []) or _DASH
    return f"[{base.get('integrity', _DASH)}, from {sources}]"


def _format_call_field(field: str, value: Any) -> str:
    if field == "outcome":
        return _format_outcome(value)
    if field in ("call_label", "result_labels"):
        return _format_label(value)
    if field == "refusal":
        if not value:
            return _DASH
        msg = str(value.get("message") or value).splitlines()[0]
        return f"[{value.get('code', 'refused')}] {_short(msg, 60)}"
    if field == "args":
        return _short(value, 70)
    if field in ("cost_bound", "cost"):
        if not value:
            return _DASH
        return _usd(value.get("usd_micros")) if isinstance(value, dict) else str(value)
    return _short(value, 60)


def _describe_call_view(view: dict[str, Any]) -> str:
    kind = view["kind"]
    target = view.get("target") or "?"
    args = _short(view.get("args"), 50)
    if kind == "refused":
        refusal = view.get("refusal") or {}
        return f"{view['identity']} REFUSED {target}({args}) [{refusal.get('code', 'refused')}]"
    if kind == "sub_run":
        return f"{view['identity']} SUB-RUN {target}({args})"
    return f"{view['identity']} {view.get('effect_kind') or 'effect'} {target}({args})"


def _diff_runs(run_a: str, run_b: str, journal_a: Any, journal_b: Any) -> dict[str, Any]:
    entries_a = _journal.entries(run_a, journal=journal_a)
    entries_b = _journal.entries(run_b, journal=journal_b)
    meta_a = _run_meta(entries_a)
    meta_b = _run_meta(entries_b)
    run_changes = [
        {"field": f, "a": meta_a.get(f), "b": meta_b.get(f)}
        for f in ("status", "code_version", "error", "output")
        if _canon(meta_a.get(f)) != _canon(meta_b.get(f))
    ]
    calls_a, order_a = _calls(entries_a)
    calls_b, order_b = _calls(entries_b)
    order = _ordered_calls(order_a, order_b)
    only_a, only_b, changed = [], [], []
    unchanged = 0
    fields = (
        "kind",
        "effect_kind",
        "target",
        "args",
        "digest",
        "effect_class",
        "call_label",
        "cost_bound",
        "outcome",
        "result_labels",
        "cost",
        "refusal",
    )
    for identity in order:
        in_a, in_b = identity in calls_a, identity in calls_b
        if in_a and not in_b:
            only_a.append(calls_a[identity])
        elif in_b and not in_a:
            only_b.append(calls_b[identity])
        else:
            a_view, b_view = calls_a[identity], calls_b[identity]
            diffs = [
                {"field": f, "a": a_view.get(f), "b": b_view.get(f)}
                for f in fields
                if _canon(a_view.get(f)) != _canon(b_view.get(f))
            ]
            if diffs:
                changed.append({"identity": identity, "changes": diffs})
            else:
                unchanged += 1
    identical = not run_changes and not only_a and not only_b and not changed
    return {
        "run_a": {"run_id": run_a, "journal": str(journal_a), **meta_a},
        "run_b": {"run_id": run_b, "journal": str(journal_b), **meta_b},
        "identical": identical,
        "run_changes": run_changes,
        "calls": {"only_in_a": only_a, "only_in_b": only_b, "changed": changed},
        "summary": {
            "only_in_a": len(only_a),
            "only_in_b": len(only_b),
            "changed": len(changed),
            "unchanged": unchanged,
        },
    }


def cmd_diff(args: argparse.Namespace) -> int:
    journal_a, journal_b = args.journal, args.journal_b or args.journal
    out = _diff_runs(args.run_a, args.run_b, journal_a, journal_b)

    def render(o: dict[str, Any]):
        verdict = "identical" if o["identical"] else "different"
        print(f"{o['run_a']['run_id']} vs {o['run_b']['run_id']}: {verdict}")
        for c in o["run_changes"]:
            print(f"  run {c['field']}: {_short(c['a'], 60)} {_ARROW} {_short(c['b'], 60)}")
        for view in o["calls"]["only_in_a"]:
            print(f"  - {_describe_call_view(view)}  (only in {o['run_a']['run_id']})")
        for view in o["calls"]["only_in_b"]:
            print(f"  + {_describe_call_view(view)}  (only in {o['run_b']['run_id']})")
        for item in o["calls"]["changed"]:
            print(f"  ~ {item['identity']}")
            for c in item["changes"]:
                print(
                    f"      {c['field']}: {_format_call_field(c['field'], c['a'])} {_ARROW} "
                    f"{_format_call_field(c['field'], c['b'])}"
                )
        s = o["summary"]
        print(
            f"{s['changed']} changed, {s['only_in_a']} only in {o['run_a']['run_id']}, "
            f"{s['only_in_b']} only in {o['run_b']['run_id']}, {s['unchanged']} unchanged"
        )

    _emit(out, args.json, render)
    return 0 if out["identical"] else 1


def _snapshot_inputs(args: argparse.Namespace) -> tuple[str, str]:
    if len(args.paths) == 2:
        return args.paths[0], args.paths[1]
    if len(args.paths) == 1:
        return args.journal, args.paths[0]
    raise _UsageError("snapshot takes [JOURNAL] RUN")


def cmd_snapshot(args: argparse.Namespace) -> int:
    journal, run = _snapshot_inputs(args)
    count = _open(journal).snapshot(run, args.out, args.until)
    out = {
        "run_id": run,
        "source": str(journal),
        "output": args.out,
        "until": args.until,
        "entries": count,
    }

    def render(o: dict[str, Any]):
        cutoff = f"through {o['until']}" if o["until"] else "whole run"
        print(f"snapshot {o['run_id']} -> {o['output']} ({o['entries']} entries, {cutoff})")

    _emit(out, args.json, render)
    return 0


def cmd_postmortem(args: argparse.Namespace) -> int:
    from . import postmortem

    try:
        data = postmortem.report(
            args.run,
            journal=args.journal,
            traces=args.traces,
            annotations=args.annotations,
            baseline=args.baseline,
        )
    except (ValueError, JacklineError) as exc:
        raise _UsageError(str(exc)) from None
    if args.out:
        Path(args.out).write_text(json.dumps(data, indent=2, ensure_ascii=False, default=str) + "\n", encoding="utf-8")
    _emit(data, args.json, lambda o: print(postmortem.render_text(o)))
    return 1 if data.get("tampered") else 0


def cmd_sandbox(args: argparse.Namespace) -> int:
    from . import sandbox

    if args.sandbox_command == "init":
        try:
            from .sandbox import DEFAULT_AGENT_IMAGE, DEFAULT_GATEWAY_IMAGE

            info = sandbox.init(
                args.directory,
                agent_image=args.agent_image or DEFAULT_AGENT_IMAGE,
                gateway_image=args.gateway_image or DEFAULT_GATEWAY_IMAGE,
                repo=args.repo,
                workspace=args.workspace,
                scope=args.scope,
                allow_hosts=args.allow_host,
                cpus=args.cpus,
                memory=args.memory,
                pids_limit=args.pids_limit,
                force=args.force,
            )
        except (OSError, ValueError) as exc:
            raise _UsageError(str(exc)) from None

        def render(o: dict[str, Any]):
            print(f"sandbox files written to {o['directory']}")
            print(f"  compose: {o['compose']}")
            print(f"  gateway config: {o['gateway_config']}")
            print(f"  workspace: {o['repo']} -> {o['workspace']}")
            print(f"  next: {o['next']}")

        _emit(info, args.json, render)
        return 0
    try:
        if args.sandbox_command == "up":
            sandbox.up(args.directory, detach=not args.no_detach)
        else:
            sandbox.down(args.directory, volumes=args.volumes)
    except (OSError, ValueError, RuntimeError) as exc:
        raise _UsageError(str(exc)) from None
    result = {"directory": str(Path(args.directory).expanduser().resolve()), "action": args.sandbox_command}
    _emit(result, args.json, lambda o: print(f"sandbox {o['action']}: {o['directory']}"))
    return 0


def cmd_ui(args: argparse.Namespace) -> int:
    from . import devtools

    journal = args.journal if Path(args.journal).is_file() else None
    if args.status:
        servers = devtools.list_devtools_servers()
        _emit(servers, args.json, lambda rows: _render_devtools_servers(rows))
        return 0
    if args.stop:
        stopped = devtools.stop_devtools_server(
            project=args.project, journal=journal, traces=args.traces, port=args.port
        )
        _emit(stopped, args.json, lambda rows: _render_devtools_stopped(rows))
        return 0 if stopped else 1
    agent = _load_agent(args.agent) if args.agent else None
    model = _load_model(args.model) if args.model else None
    if args.playground_budget_usd is not None and args.playground_budget_usd <= 0:
        raise _UsageError("--playground-budget-usd must be positive")
    try:
        devtools.serve(
            journal=journal,
            traces=args.traces,
            host=args.host,
            port=args.port,
            project=args.project,
            annotations=args.annotations,
            evals=args.eval_report,
            online_evals=args.online_eval,
            agent=agent,
            model=model,
            agent_spec=args.agent,
            model_spec=args.model,
            playground_budget_usd=args.playground_budget_usd,
            datasets=args.dataset,
            gateway_url=args.gateway_url,
            admin_key_env=args.admin_key_env,
        )
    except OSError as exc:
        raise _UsageError(str(exc)) from None
    return 0


def _render_devtools_servers(rows: list[dict[str, Any]]) -> None:
    if not rows:
        print("No active Jackline devtools servers.")
        return
    for row in rows:
        print(f"{row.get('project', '?'):<20} {row.get('url', '?'):<28} pid={row.get('pid', '?')}")


def _render_devtools_stopped(rows: list[dict[str, Any]]) -> None:
    if not rows:
        print("No matching Jackline devtools server was running.")
        return
    for row in rows:
        print(f"Stopped Jackline devtools for {row.get('project', '?')} at {row.get('url', '?')}")


def _eval_report(args: argparse.Namespace) -> dict[str, Any]:
    from . import evals

    try:
        dataset = evals.load_dataset(args.cases)
        name, cases = dataset["name"], dataset["cases"]
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        raise _UsageError(f"can't read eval cases `{args.cases}`: {exc}") from None
    agent = _load_agent(args.agent) if args.agent else None
    if args.judge and args.judge_model:
        raise _UsageError("use either --judge or --judge-model, not both")
    if getattr(args, "judge_preset", None) and not args.judge_model:
        raise _UsageError("--judge-preset needs --judge-model")
    judge = _load_agent(args.judge) if args.judge else None
    if args.judge_model:
        from ._run import Budget

        try:
            model = _load_model(args.judge_model)
        except _UsageError:
            raise
        judge_budget = Budget(usd=args.judge_budget_usd) if args.judge_budget_usd is not None else None
        judge = evals.llm_judge(
            model,
            args.rubric or "",
            preset=getattr(args, "judge_preset", None),
            budget=judge_budget,
        )
    report = evals.run_eval(cases, journal=args.journal, agent=agent, judge=judge, name=name)
    report["dataset"] = {k: dataset[k] for k in ("name", "version", "content_sha256")}
    if args.baseline:
        try:
            baseline = json.loads(Path(args.baseline).read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            raise _UsageError(f"can't read baseline `{args.baseline}`: {exc}") from None
        report["comparison"] = evals.compare_reports(baseline, report)
    if args.judge_model:
        report["judge"] = {
            "model": args.judge_model,
            "rubric": args.rubric or "",
            "budget_usd": args.judge_budget_usd if args.judge_budget_usd is not None else 0.25,
        }
        if getattr(args, "judge_preset", None):
            report["judge"]["preset"] = args.judge_preset
    if args.calibrate:
        try:
            report["judge_calibration"] = evals.calibrate_judge(report, args.calibrate)
        except OSError as exc:
            raise _UsageError(f"can't read annotations `{args.calibrate}`: {exc}") from None
    return report


def cmd_eval(args: argparse.Namespace) -> int:
    report = _eval_report(args)
    if args.out:
        Path(args.out).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    def render(o: dict[str, Any]):
        for case in o["cases"]:
            mark = _OK if case["passed"] else _FAIL
            print(f"{mark} {case['id']} ({case['run_id']})")
            for check in case["checks"]:
                if not check["passed"]:
                    print(f"    {check['name']}: {check.get('detail') or 'failed'}")
        print(f"{o['passed']}/{o['total']} cases passed")
        comp = o.get("comparison")
        if comp:
            if comp["regressions"]:
                print(f"Regressions: {', '.join(r['id'] for r in comp['regressions'])}")
            if comp["fixed"]:
                print(f"Fixed: {', '.join(r['id'] for r in comp['fixed'])}")
        cal = o.get("judge_calibration")
        if cal:
            kappa = "n/a" if cal["kappa"] is None else f"{cal['kappa']:.3f}"
            print(
                f"Judge calibration: {cal['samples']} labeled, accuracy={cal['accuracy']:.3f}, "
                f"kappa={kappa}, disagreements={len(cal['disagreements'])}"
            )

    _emit(report, args.json, render)
    regressions = bool(report.get("comparison", {}).get("regressions"))
    return 1 if report["failed"] or regressions else 0


def cmd_gate(args: argparse.Namespace) -> int:
    from .policy import Policy
    from .simulate import format_report, simulate

    if args.min_kappa is not None and not args.calibrate:
        raise _UsageError("--min-kappa needs --calibrate ANNOTATIONS.jsonl")
    if args.min_accuracy is not None and not args.calibrate:
        raise _UsageError("--min-accuracy needs --calibrate ANNOTATIONS.jsonl")
    if args.min_kappa is not None and not -1.0 <= args.min_kappa <= 1.0:
        raise _UsageError("--min-kappa must be between -1 and 1")
    if args.min_accuracy is not None and not 0.0 <= args.min_accuracy <= 1.0:
        raise _UsageError("--min-accuracy must be between 0 and 1")
    if args.max_blocked_runs < 0:
        raise _UsageError("--max-blocked-runs must be non-negative")

    eval_report = _eval_report(args)
    regressions = bool(eval_report.get("comparison", {}).get("regressions"))
    checks: list[dict[str, Any]] = [
        {
            "name": "eval",
            "ok": not eval_report["failed"] and not regressions,
            "total": eval_report["total"],
            "passed": eval_report["passed"],
            "failed": eval_report["failed"],
            "regressions": [r["id"] for r in (eval_report.get("comparison") or {}).get("regressions", [])],
            "dataset": eval_report.get("dataset"),
        }
    ]
    if args.calibrate:
        cal = eval_report.get("judge_calibration") or {}
        cal_ok = True
        if args.min_kappa is not None:
            cal_ok = cal_ok and cal.get("kappa") is not None and float(cal["kappa"]) >= args.min_kappa
        if args.min_accuracy is not None:
            cal_ok = cal_ok and float(cal.get("accuracy") or 0.0) >= args.min_accuracy
        checks.append(
            {
                "name": "judge_calibration",
                "ok": cal_ok,
                "samples": cal.get("samples"),
                "accuracy": cal.get("accuracy"),
                "kappa": cal.get("kappa"),
                "min_accuracy": args.min_accuracy,
                "min_kappa": args.min_kappa,
            }
        )
    simulation = None
    if args.policy:
        try:
            policy = Policy.load(args.policy)
        except ImportError:
            raise _UsageError(
                "reading a YAML policy needs PyYAML: pip install pyyaml, or pass a .json policy"
            ) from None
        except OSError as exc:
            raise _UsageError(f"can't read policy `{args.policy}`: {exc}") from None
        except Exception as exc:
            raise _UsageError(f"invalid policy `{args.policy}`: {exc}") from None
        try:
            simulation = simulate(policy, args.journal, _parse_since(args.since))
        except ValueError as exc:
            raise _UsageError(str(exc)) from None
        blocked = int(simulation.get("runs_blocked") or 0)
        checks.append(
            {
                "name": "policy_simulation",
                "ok": blocked <= args.max_blocked_runs,
                "runs_blocked": blocked,
                "max_blocked_runs": args.max_blocked_runs,
                "runs_need_human": simulation.get("runs_need_human"),
                "runs": simulation.get("runs"),
                "evaluated": simulation.get("evaluated"),
            }
        )
    report = {
        "type": "jackline-ci-gate/1",
        "version": 1,
        "ok": all(check["ok"] for check in checks),
        "checks": checks,
        "eval": eval_report,
    }
    if simulation is not None:
        report["policy_simulation"] = simulation
    if args.out:
        Path(args.out).write_text(
            json.dumps(report, indent=2, ensure_ascii=False, default=str) + "\n", encoding="utf-8"
        )

    def render(o: dict[str, Any]):
        for check in o["checks"]:
            mark = _OK if check["ok"] else _FAIL
            if check["name"] == "eval":
                print(f"{mark} eval: {check['passed']}/{check['total']} cases passed, failed={check['failed']}")
            elif check["name"] == "judge_calibration":
                kappa = "n/a" if check.get("kappa") is None else f"{check['kappa']:.3f}"
                print(
                    f"{mark} judge calibration: samples={check.get('samples')}, "
                    f"accuracy={check.get('accuracy')}, kappa={kappa}"
                )
            elif check["name"] == "policy_simulation":
                print(
                    f"{mark} policy simulation: runs_blocked={check['runs_blocked']} "
                    f"(max {check['max_blocked_runs']}), need_human={check.get('runs_need_human')}, "
                    f"evaluated={check.get('evaluated')}"
                )
                if o.get("policy_simulation"):
                    print(format_report(o["policy_simulation"]))
        print("gate: " + ("PASS" if o["ok"] else "FAIL"))

    _emit(report, args.json, render)
    return 0 if report["ok"] else 1


def cmd_dev(args: argparse.Namespace) -> int:
    from . import dev

    try:
        return dev.run_dev(
            args.config,
            gateway_bin=args.gateway_bin,
            ui_port=args.ui_port,
            project=args.project,
            traces=args.traces,
            annotations=args.annotations,
            datasets=args.dataset,
            evals=args.eval_report,
            gateway_url=args.gateway_url,
            admin_key_env=args.admin_key_env,
            no_ui=args.no_ui,
        )
    except ValueError as exc:
        raise _UsageError(str(exc)) from None


def cmd_init(args: argparse.Namespace) -> int:
    from . import init

    try:
        result = init.scaffold(
            args.directory,
            framework=args.framework,
            scope=args.scope,
            force=args.force,
        )
    except ValueError as exc:
        raise _UsageError(str(exc)) from None

    def render(o: dict[str, Any]) -> None:
        print(f"Created {', '.join(Path(p).name for p in o['files'])} in {o['directory']}")
        print(f"Scope: {o['scope']}")
        print(f"Snippet for {o['framework']}:")
        for line in o["snippet"].splitlines():
            print(f"  {line}")
        print("Next:")
        for command in o["next"]:
            print(f"  {command}")

    _emit(result, args.json, render)
    return 0


def cmd_rollout_gate(args: argparse.Namespace) -> int:
    from . import evals

    def load(path: str) -> dict[str, Any]:
        try:
            value = json.loads(Path(path).read_text(encoding="utf-8"))
        except (OSError, json.JSONDecodeError) as exc:
            raise _UsageError(f"can't read eval report `{path}`: {exc}") from None
        if not isinstance(value, dict):
            raise _UsageError(f"eval report `{path}` must be a JSON object")
        return value

    try:
        report = evals.rollout_gate(
            load(args.control),
            load(args.candidate),
            max_regressions=args.max_regressions,
            min_pass_rate_delta=args.min_delta,
            min_cases=args.min_cases,
            label=args.label,
        )
    except ValueError as exc:
        raise _UsageError(str(exc)) from None
    if args.out:
        Path(args.out).write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    def render(o: dict[str, Any]) -> None:
        for check in o["checks"]:
            mark = _OK if check["ok"] else _FAIL
            if check["name"] == "cases":
                print(
                    f"{mark} cases: control={check['control_cases']} candidate={check['candidate_cases']} min={check['min_cases']}"
                )
                if check["missing"]:
                    print(f"    missing: {', '.join(check['missing'])}")
            elif check["name"] == "regressions":
                print(f"{mark} regressions: {len(check['regressions'])} (max {check['max_regressions']})")
                if check["regressions"]:
                    print(f"    regressed: {', '.join(check['regressions'])}")
            elif check["name"] == "pass_rate":
                print(
                    f"{mark} pass rate: {check['control_pass_rate']:.3f} -> {check['candidate_pass_rate']:.3f} "
                    f"(delta {check['delta']:+.3f}, min {check['min_delta']:+.3f})"
                )
        print("rollout gate: " + ("PASS" if o["ok"] else "FAIL"))

    _emit(report, args.json, render)
    return 0 if report["ok"] else 1


def cmd_incident(args: argparse.Namespace) -> int:
    from . import incident

    if args.promote and not args.annotations:
        # default path is derived from the journal; still fine
        pass
    since_ms = _parse_since(args.since) if args.since else None
    try:
        report = incident.run(
            args.run,
            journal=args.journal,
            traces=args.traces,
            annotations_path=args.annotations,
            label=args.label,
            note=args.note or "",
            author=args.author or "local",
            tags=args.tag,
            promote=args.promote,
            policy_path=args.policy,
            since_ms=since_ms,
        )
    except ValueError as exc:
        raise _UsageError(str(exc)) from None
    except ImportError:
        raise _UsageError("reading a YAML policy needs PyYAML: pip install pyyaml, or pass a .json policy") from None
    except OSError as exc:
        raise _UsageError(f"incident input is unreadable: {exc}") from None
    if args.out:
        Path(args.out).write_text(
            json.dumps(report, indent=2, ensure_ascii=False, default=str) + "\n", encoding="utf-8"
        )
    _emit(report, args.json, lambda o: print(incident.render_text(o), end=""))
    return 0


def _cli_secret(name: str) -> str | None:
    value = os.environ.get(name)
    if value and value.strip():
        return value.strip()
    file_path = os.environ.get(name + "_FILE")
    if file_path and file_path.strip():
        try:
            text = Path(file_path.strip()).read_text(encoding="utf-8").strip()
        except OSError:
            return None
        return text or None
    return None


def cmd_online_evals(args: argparse.Namespace) -> int:
    from . import evals, online_evals

    try:
        rules = online_evals.load_rules(args.rules)
    except (OSError, ValueError, json.JSONDecodeError) as exc:
        raise _UsageError(f"can't read online-eval rules `{args.rules}`: {exc}") from None
    if args.judge and args.judge_model:
        raise _UsageError("use either --judge or --judge-model, not both")
    if getattr(args, "judge_preset", None) and not args.judge_model:
        raise _UsageError("--judge-preset needs --judge-model")
    if args.interval <= 0:
        raise _UsageError("--interval must be positive")
    if args.judge_budget_usd is not None and args.judge_budget_usd <= 0:
        raise _UsageError("--judge-budget-usd must be positive")
    judge = _load_agent(args.judge) if args.judge else None
    if args.judge_model:
        from ._run import Budget

        model = _load_model(args.judge_model)
        budget = Budget(usd=args.judge_budget_usd) if args.judge_budget_usd is not None else None
        judge = evals.llm_judge(
            model,
            args.rubric or "",
            preset=getattr(args, "judge_preset", None),
            budget=budget,
        )
    out = Path(args.out) if args.out else Path(str(args.journal) + ".online-evals.jsonl")
    alert_secret = _cli_secret(args.alert_secret_env) if args.alert_secret_env else None
    if args.alert_url and not (args.alert_url.startswith("http://") or args.alert_url.startswith("https://")):
        raise _UsageError("--alert-url must start with http:// or https://")
    while True:
        new_records = online_evals.run_once(
            rules,
            journal=args.journal,
            out=out,
            judge=judge,
            alert_url=args.alert_url,
            alert_secret=alert_secret,
        )
        if args.json:
            if args.once:
                print(json.dumps(new_records, indent=2, ensure_ascii=False, default=str))
            else:
                print(json.dumps({"new": new_records}, ensure_ascii=False, default=str))
        else:
            for record in new_records:
                mark = _OK if record.get("passed") else _FAIL
                print(f"{mark} {record.get('rule_id')} {record.get('run_id')}")
                for check in record.get("checks", []):
                    if not check.get("passed"):
                        print(f"    {check.get('name')}: {check.get('detail') or 'failed'}")
        if args.once:
            return 1 if any(not record.get("passed") for record in new_records) else 0
        time.sleep(args.interval)


def _annotations_file(args: argparse.Namespace) -> Path:
    from . import annotations

    return Path(args.annotations) if args.annotations else annotations.default_path(args.journal)


def cmd_annotate(args: argparse.Namespace) -> int:
    from . import annotations

    target = "span" if args.span else "run"
    target_id = args.span or args.run
    try:
        record = annotations.add(
            _annotations_file(args),
            target=target,
            target_id=target_id,
            label=args.label,
            note=args.note or "",
            author=args.author or "local",
            run_id=args.run,
            span_id=args.span,
            trace_id=args.trace,
            tags=args.tag,
            assignee=args.assignee,
        )
    except ValueError as exc:
        raise _UsageError(str(exc)) from None
    _emit(record, args.json, lambda o: print(f"{o['id']} {o['target']} {o['target_id']} [{o['label']}]"))
    return 0


def cmd_annotations(args: argparse.Namespace) -> int:
    from . import annotations

    if args.agreement:
        result = annotations.agreement(_annotations_file(args))

        def render(o: dict[str, Any]) -> None:
            print(f"{o['targets']} targets, {len(o['raters'])} raters")
            for pair in o["pairwise"]:
                kappa = "n/a" if pair["kappa"] is None else f"{pair['kappa']:.3f}"
                print(
                    f"  {pair['left']} vs {pair['right']}: {pair['targets']} targets, "
                    f"agreement={pair['agreement']:.3f}, kappa={kappa}"
                )

        _emit(result, args.json, render)
        return 0
    if args.adjudicate:
        try:
            record = annotations.adjudicate(
                _annotations_file(args),
                args.adjudicate,
                args.label or "",
                note=args.note or "",
                author=args.actor or "local",
            )
        except ValueError as exc:
            raise _UsageError(str(exc)) from None
        _emit(
            record,
            args.json,
            lambda o: print(f"{o['id']} adjudicated: {o['adjudicated_label']} by {o['adjudicated_by']}"),
        )
        return 0
    if args.comment:
        if args.text is None:
            raise _UsageError("--comment needs --text")
        try:
            record = annotations.comment(_annotations_file(args), args.comment, args.text, author=args.actor or "local")
        except ValueError as exc:
            raise _UsageError(str(exc)) from None
        _emit(record, args.json, lambda o: print(f"{o['id']} on {o['annotation_id']}: {o['body']}"))
        return 0
    if args.bulk_update:
        if args.update:
            raise _UsageError("use either --update or --bulk-update, not both")
        kwargs: dict[str, Any] = {}
        if args.status is not None:
            kwargs["status"] = args.status
        if args.assignee is not None:
            kwargs["assignee"] = args.assignee
        if args.note is not None:
            kwargs["note"] = args.note
        try:
            records = annotations.bulk_update(
                _annotations_file(args), args.bulk_update, actor=args.actor or "local", **kwargs
            )
        except ValueError as exc:
            raise _UsageError(str(exc)) from None
        _emit(
            records,
            args.json,
            lambda rows: [print(f"{o['id']} [{o['status']}] {o.get('assignee') or 'unassigned'}") for o in rows],
        )
        return 0
    if args.update:
        kwargs: dict[str, Any] = {}
        if args.status is not None:
            kwargs["status"] = args.status
        if args.assignee is not None:
            kwargs["assignee"] = args.assignee
        if args.note is not None:
            kwargs["note"] = args.note
        try:
            record = annotations.update(_annotations_file(args), args.update, actor=args.actor or "local", **kwargs)
        except ValueError as exc:
            raise _UsageError(str(exc)) from None
        _emit(record, args.json, lambda o: print(f"{o['id']} [{o['status']}] {o.get('assignee') or 'unassigned'}"))
        return 0
    if args.promote:
        from . import evals

        try:
            dataset = evals.cases_from_annotations(
                _annotations_file(args),
                journal=args.journal,
                label=args.label,
                tag=args.tag,
                name=Path(args.promote).stem,
            )
        except ValueError as exc:
            raise _UsageError(str(exc)) from None
        Path(args.promote).write_text(json.dumps(dataset, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        _emit(
            dataset,
            args.json,
            lambda o: print(f"{o['promoted']} eval case(s) written to {args.promote} ({o['skipped']} skipped)"),
        )
        return 0

    rows = annotations.all(
        _annotations_file(args),
        run_id=args.run,
        span_id=args.span,
        trace_id=args.trace,
        label=args.label,
        author=args.author,
        tag=args.tag,
        status=args.status,
        assignee=args.assignee,
    )

    def render(rows):
        if not rows:
            print("No annotations.")
            return
        for row in rows:
            note = f" — {row['note']}" if row.get("note") else ""
            tags = f" tags={','.join(row['tags'])}" if row.get("tags") else ""
            status = f" status={row.get('status') or 'open'}"
            assignee = f" assignee={row['assignee']}" if row.get("assignee") else ""
            print(
                f"{row['id']} {row['target']}:{row['target_id']} [{row['label']}] {row.get('author') or 'local'}{status}{assignee}{tags}{note}"
            )

    _emit(rows, args.json, render)
    return 0


def cmd_playground(args: argparse.Namespace) -> int:
    from . import playground
    from ._run import Budget

    agent = _load_agent(args.agent)
    model = _load_model(args.model) if args.model else None
    if args.save_case and not args.out_journal:
        raise _UsageError("--save-case needs --out-journal FILE so the new run can be re-run by evals")
    try:
        report = playground.run(
            agent,
            args.run,
            journal=args.journal,
            prompt=args.prompt,
            system=args.system,
            model=model,
            budget=Budget(usd=args.budget_usd) if args.budget_usd is not None else None,
            out_journal=args.out_journal,
        )
        if args.save_case:
            report["saved_case"] = playground.save_case(args.save_case, report)
    except (ValueError, TypeError, JacklineError) as exc:
        raise _UsageError(str(exc)) from None

    def render(o: dict[str, Any]):
        mark = _OK if o["status"] == "completed" else _FAIL
        print(f"{mark} playground {o['new_run_id']} ({o['status']})")
        print(f"  original: {o['old']['status']} -> new: {o['new']['status']}")
        print(f"  output: {_short(o['old']['output'], 70)} {_ARROW} {_short(o['new']['output'], 70)}")
        calls = len(o["new"]["llm_calls"])
        cost = o["spent"].get("usd_micros") if isinstance(o["spent"], dict) else None
        print(f"  llm calls: {calls}, spent: {_usd(cost)}")
        if o.get("saved_case"):
            print(f"  saved case: {o['saved_case']['id']}")

    _emit(report, args.json, render)
    return 0 if report["status"] == "completed" else 1


def cmd_policy_simulate(args: argparse.Namespace) -> int:
    from .policy import Policy
    from .simulate import format_report, simulate

    try:
        policy = Policy.load(args.policy)
    except ImportError:
        raise _UsageError("reading a YAML policy needs PyYAML: pip install pyyaml, or pass a .json policy") from None
    except OSError as exc:
        raise _UsageError(f"can't read policy `{args.policy}`: {exc}") from None
    except Exception as exc:
        raise _UsageError(f"invalid policy `{args.policy}`: {exc}") from None

    try:
        out = simulate(policy, args.journal, _parse_since(args.since))
    except ValueError as exc:
        raise _UsageError(str(exc)) from None

    _emit(out, args.json, lambda o: print(format_report(o)))
    return 0


# ---------------------------------------------------------------- saves

_SAVE_KINDS = {
    "budget": "over budget",
    "deadline": "past the run's deadline",
    "no_price": "on a model with no price (its cost couldn't be bounded)",
    "capability": "outside the agent's permissions",
    "policy": "against a data-flow or tool policy rule",
    "approval_required": "that needed a person's approval none was there to give",
}

_GATEWAY_REFUSALS = {
    "refused_budget": "budget",
    "refused_rate": "budget",
    "refused_unknown_price": "no_price",
    "refused_unapproved_model": "policy",
    "refused_burn_rate": "policy",
}


def _parse_since(text: str | None) -> int | None:
    if not text:
        return None
    units = {"d": 86_400_000, "h": 3_600_000, "m": 60_000}
    if len(text) < 2 or text[-1] not in units or not text[:-1].isdigit():
        raise _UsageError(f"--since takes a number and d, h or m, like 7d (got `{text}`)")
    return int(text[:-1]) * units[text[-1]]


def _saves(journal: str, since_ms: int | None) -> dict[str, Any]:
    import time

    cutoff = None if since_ms is None else int(time.time() * 1000) - since_ms
    refused: dict[str, int] = {}
    refused_up_to_micros = 0
    by_target: dict[str, int] = {}
    denied = 0
    duplicates_prevented = 0
    held_in_doubt = 0
    tampered: list[str] = []
    recent: list[dict[str, Any]] = []
    runs = 0
    for run_id in _journal.runs(journal=journal):
        try:
            entries = _journal.entries(run_id, journal=journal)
        except JacklineError as exc:
            tampered.append(f"{run_id}: {exc}")
            continue
        started = entries[0].get("started_at_ms") if entries else None
        if cutoff is not None and (started is None or started < cutoff):
            continue
        runs += 1
        for e in entries:
            kind = e["kind"]
            if _is_gateway_call(e):
                args = e.get("args") or {}
                verdict = str(args.get("verdict") or "")
                code = _GATEWAY_REFUSALS.get(verdict)
                if code is not None:
                    refused[code] = refused.get(code, 0) + 1
                    target = str(args.get("model") or args.get("endpoint") or "?")
                    by_target[target] = by_target.get(target, 0) + 1
                    if code == "budget":
                        refused_up_to_micros += int(args.get("reserved_micros") or 0)
                    recent.append(
                        {
                            "at_ms": args.get("started_ms") or started,
                            "run_id": run_id,
                            "call": _identity(e),
                            "kind": code,
                            "what": f"gateway {args.get('endpoint') or 'call'} {target}: {verdict}",
                        }
                    )
                continue
            if kind == "result":
                out = e.get("outcome") or {}
                val = out.get("value") if out.get("status") == "ok" else None
                if isinstance(val, dict) and val.get("gateway_call"):
                    detail = val.get("tool_detail")
                    try:
                        findings = json.loads(detail) if isinstance(detail, str) and detail else []
                    except ValueError:
                        findings = []
                    for f in findings if isinstance(findings, list) else []:
                        if not isinstance(f, dict):
                            continue
                        approval = f.get("approval")
                        status = approval.get("status") if isinstance(approval, dict) else None
                        if status == "denied":
                            denied += 1
                            recent.append(
                                {
                                    "at_ms": val.get("finished_ms") or started,
                                    "run_id": run_id,
                                    "call": f.get("call_id") or "?",
                                    "kind": "denied",
                                    "what": f"denied by {approval.get('by') or 'a person'}: "
                                    + _short(approval.get("reason", ""), 120),
                                }
                            )
                            continue
                        if not f.get("blocked"):
                            continue
                        tool = str(f.get("tool") or "?")
                        refused["policy"] = refused.get("policy", 0) + 1
                        by_target[tool] = by_target.get(tool, 0) + 1
                        recent.append(
                            {
                                "at_ms": val.get("finished_ms") or started,
                                "run_id": run_id,
                                "call": f.get("call_id") or "?",
                                "kind": "policy",
                                "what": f"{tool}: {f.get('rule') or 'policy'}: "
                                + _short(" ".join(str(f.get("message") or "").split()), 160),
                            }
                        )
                    continue
            if kind == "refused":
                ref = e.get("refusal", {})
                code = ref.get("code", "other")
                if code == "approval_denied":
                    continue  # counted once, as the person's denial below
                refused[code] = refused.get(code, 0) + 1
                by_target[e.get("target", "?")] = by_target.get(e.get("target", "?"), 0) + 1
                if code == "budget" and ref.get("dimension") == "usd_micros" and ref.get("needed"):
                    refused_up_to_micros += int(ref["needed"])
                recent.append(
                    {
                        "at_ms": started,
                        "run_id": run_id,
                        "call": _identity(e),
                        "kind": code,
                        "what": f"{e.get('target', '?')}: " + _short(" ".join(ref.get("message", "").split()), 160),
                    }
                )
            elif kind == "approval_decided" and not e.get("approved"):
                denied += 1
                recent.append(
                    {
                        "at_ms": started,
                        "run_id": run_id,
                        "call": _identity(e),
                        "kind": "denied",
                        "what": f"denied by {e.get('by') or 'a person'}: {_short(e.get('reason', ''), 120)}",
                    }
                )
            elif kind == "in_doubt_resolved" and e.get("committed"):
                duplicates_prevented += 1
        if _summary(run_id, entries)["status"] == "in_doubt":
            held_in_doubt += 1
    recent.sort(key=lambda i: i["at_ms"] or 0, reverse=True)
    return {
        "runs": runs,
        "calls_refused": refused,
        "refused_spend_up_to_usd": refused_up_to_micros / 1e6,
        "refused_calls_by_tool": dict(sorted(by_target.items(), key=lambda kv: -kv[1])),
        "actions_denied_by_a_person": denied,
        "duplicate_actions_prevented": duplicates_prevented,
        "runs_held_in_doubt": held_in_doubt,
        "runs_failing_verification": tampered,
        "recent": recent[:10],
    }


def cmd_saves(args: argparse.Namespace) -> int:
    out = _saves(args.journal, _parse_since(args.since))

    def render(o):
        print(f"What the guardrails stopped ({o['runs']} runs)")
        lines = []
        for code, n in sorted(o["calls_refused"].items(), key=lambda kv: -kv[1]):
            line = f"  {n} calls refused {_SAVE_KINDS.get(code, f'({code})')}"
            if code == "budget" and o["refused_spend_up_to_usd"]:
                line += f": up to ${o['refused_spend_up_to_usd']:.2f} not spent"
            lines.append(line)
        if o["actions_denied_by_a_person"]:
            lines.append(f"  {o['actions_denied_by_a_person']} actions denied by a person at approval")
        if o["duplicate_actions_prevented"]:
            lines.append(
                f"  {o['duplicate_actions_prevented']} irreversible actions not repeated after a crash "
                "(they had already gone through)"
            )
        if o["runs_held_in_doubt"]:
            lines.append(
                f"  {o['runs_held_in_doubt']} runs stopped for a person instead of retrying an irreversible call"
            )
        print("\n".join(lines) if lines else "  nothing refused, denied or held")
        if o["refused_calls_by_tool"]:
            tools = ", ".join(f"{t} ×{n}" for t, n in list(o["refused_calls_by_tool"].items())[:8])
            print(f"Refused, by tool: {tools}")
        if o["recent"]:
            print("Most recent (see each with `jackline explain RUN CALL`):")
            for i in o["recent"]:
                print(f"  {i['run_id']} {i['call']}  {i['what']}")
        if o["runs_failing_verification"]:
            print("Runs that failed verification (possible tampering):")
            for t in o["runs_failing_verification"]:
                print(f"  {t}")
        print(
            "Money is an upper bound: each refused call's worst case, not a proven saving. "
            "A refusal means a call broke a rule, not that it was an attack."
        )

    _emit(out, args.json, render)
    return 1 if out["runs_failing_verification"] else 0


def _replay_one(agent, run_id: str, journal: str) -> dict[str, Any]:
    try:
        result = asyncio.run(_replay(agent, run_id, journal=journal))
        return {"run_id": run_id, "ok": True, "status": result.status}
    except Divergence as exc:
        return {"run_id": run_id, "ok": False, "divergence": str(exc)}
    except JacklineError as exc:
        return {"run_id": run_id, "ok": False, "error": str(exc)}


def cmd_replay(args: argparse.Namespace) -> int:
    out = _replay_one(_load_agent(args.agent), args.run, args.journal)

    def render(o):
        print(
            f"{_OK} {o['run_id']} replayed offline ({o['status']}), no model or tool calls"
            if o["ok"]
            else f"{_FAIL} {o['run_id']}: {o.get('divergence') or o.get('error')}"
        )

    _emit(out, args.json, render)
    return 0 if out["ok"] else 1


def cmd_verify(args: argparse.Namespace) -> int:
    agent = _load_agent(args.agent)
    results = []
    for run_id in _journal.runs(journal=args.journal):
        if _summary(run_id, _journal.entries(run_id, journal=args.journal))["status"] in ("completed", "failed"):
            results.append(_replay_one(agent, run_id, args.journal))
    bad = [r for r in results if not r["ok"]]

    def render(results):
        for r in results:
            print(
                (f"{_OK} " if r["ok"] else f"{_FAIL} ")
                + r["run_id"]
                + ("" if r["ok"] else f": {r.get('divergence') or r.get('error')}")
            )
        print(f"\n{len(results) - len(bad)}/{len(results)} runs replay cleanly")

    _emit(results, args.json, render)
    return 1 if bad else 0


# ---------------------------------------------------------------- check

_NONDETERMINISTIC = {
    ("time", "time"): "use run.now()",
    ("time", "monotonic"): "use run.now()",
    ("datetime", "now"): "use run.now()",
    ("datetime", "utcnow"): "use run.now()",
    ("uuid", "uuid4"): "use run.uuid()",
    ("os", "urandom"): "use run.random() or run.uuid()",
    ("asyncio", "gather"): "use run.gather() so parallel calls replay correctly",
}
_UNMEDIATED_MODULES = {
    "requests",
    "httpx",
    "urllib",
    "urllib3",
    "http",
    "aiohttp",
    "subprocess",
    "socket",
    "openai",
    "anthropic",
    "boto3",
    "botocore",
    "google",
    "cohere",
    "mistralai",
    "litellm",
    "ollama",
    "groq",
    "together",
    "replicate",
}
_MODEL_CALL_SUFFIXES = (
    "messages.create",
    "chat.completions.create",
    "responses.create",
    "generate_content",
    "generate_content_stream",
    "interactions.create",
    "invoke_model",
)
_SAFE_URLLIB = {"parse", "error"}


def _is_unmediated_call(name: str) -> bool:
    parts = name.split(".")
    if parts[0] == "os" and len(parts) >= 2:
        fn = parts[1]
        if fn in ("system", "popen", "fork") or fn.startswith(("spawn", "exec")):
            return True
    if parts[0] in _UNMEDIATED_MODULES:
        if parts[0] == "urllib" and len(parts) >= 2 and parts[1] in _SAFE_URLLIB:
            return False
        return True
    return False


def _check_file(path: Path) -> list[dict[str, Any]]:
    tree = ast.parse(path.read_text(), filename=str(path))
    findings = []
    module_aliases: dict[str, str] = {}
    name_aliases: dict[str, str] = {}
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                if alias.asname:
                    module_aliases[alias.asname] = alias.name
        elif isinstance(node, ast.ImportFrom) and node.module:
            for alias in node.names:
                if alias.name != "*":
                    name_aliases[alias.asname or alias.name] = f"{node.module}.{alias.name}"

    def resolve(name: str) -> str:
        if "." not in name:
            return name_aliases.get(name, name)
        parts = name.split(".")
        parts[0] = module_aliases.get(parts[0], parts[0])
        return ".".join(parts)

    def is_agent(fn: ast.AST) -> bool:
        if not isinstance(fn, (ast.FunctionDef, ast.AsyncFunctionDef)) or not fn.args.args:
            return False
        first = fn.args.args[0]
        ann = ast.unparse(first.annotation) if first.annotation else ""
        return first.arg == "run" or ann.endswith("Run")

    for fn in ast.walk(tree):
        if not is_agent(fn):
            continue
        for node in ast.walk(fn):
            if not isinstance(node, ast.Call):
                continue
            name = ast.unparse(node.func)
            resolved = resolve(name)
            parts = resolved.split(".")
            if len(parts) >= 2 and (parts[-2], parts[-1]) in _NONDETERMINISTIC:
                findings.append(
                    {
                        "file": str(path),
                        "line": node.lineno,
                        "call": name,
                        "advice": _NONDETERMINISTIC[(parts[-2], parts[-1])],
                    }
                )
            elif parts[0] == "random" and len(parts) == 2:
                findings.append({"file": str(path), "line": node.lineno, "call": name, "advice": "use run.random()"})
            elif _is_unmediated_call(resolved):
                findings.append(
                    {
                        "file": str(path),
                        "line": node.lineno,
                        "call": name,
                        "advice": "calls the outside world without Jackline (spec N1); wrap it in a @jl.tool",
                    }
                )
            elif any(resolved.endswith(suffix) for suffix in _MODEL_CALL_SUFFIXES):
                findings.append(
                    {
                        "file": str(path),
                        "line": node.lineno,
                        "call": name,
                        "advice": "calls a model directly; use run.llm() so it is budgeted, labelled and recorded",
                    }
                )
    return findings


def cmd_check(args: argparse.Namespace) -> int:
    files: list[Path] = []
    for p in map(Path, args.paths):
        files += sorted(p.rglob("*.py")) if p.is_dir() else [p]
    findings = [f for path in files for f in _check_file(path)]

    def render(findings):
        for f in findings:
            print(f"{f['file']}:{f['line']}: {f['call']} {_DASH} {f['advice']}")
        print(
            f"{len(findings)} finding{'s' if len(findings) != 1 else ''} in {len(files)} file{'s' if len(files) != 1 else ''} (best-effort: this can't see everything)"
        )

    _emit(findings, args.json, render)
    return 1 if findings else 0


def cmd_prompts(args: argparse.Namespace) -> int:
    from . import prompts

    action = getattr(args, "prompts_action", None)
    if action == "save":
        template = args.template
        if args.template_file:
            if template is not None:
                raise _UsageError("use either --template or --template-file, not both")
            try:
                template = Path(args.template_file).read_text(encoding="utf-8")
            except OSError as exc:
                raise _UsageError(f"can't read template file `{args.template_file}`: {exc}") from None
        if template is None:
            raise _UsageError("prompts save needs --template or --template-file")
        try:
            record = prompts.register(
                args.store,
                args.name,
                template,
                tags=args.tag,
                note=args.note,
                author=args.author,
            )
        except ValueError as exc:
            raise _UsageError(str(exc)) from None
        _emit(record, args.json, lambda r: print(f"saved {args.name} {r['id']} ({r['content_sha256'][:12]})"))
        return 0
    if action == "show":
        try:
            record = prompts.resolve(args.store, args.name, tag=args.tag, version=args.version)
        except ValueError as exc:
            raise _UsageError(str(exc)) from None
        _emit(record, args.json, lambda r: print(r["template"]))
        return 0
    if action == "list":
        try:
            listing = prompts.list_prompts(args.store, args.name)
        except ValueError as exc:
            raise _UsageError(str(exc)) from None

        def render(o):
            if not o["prompts"]:
                print("no prompts in store")
                return
            for name, entry in o["prompts"].items():
                tags = ", ".join(f"{t}={v}" for t, v in sorted(entry["tags"].items())) or "none"
                print(f"{name}: latest={entry['latest']} versions={len(entry['versions'])} tags={tags}")

        _emit(listing, args.json, render)
        return 0
    if action == "tag":
        try:
            result = prompts.tag(args.store, args.name, args.version, args.tag)
        except ValueError as exc:
            raise _UsageError(str(exc)) from None
        _emit(result, args.json, lambda r: print(f"{r['name']}: {r['tag']} -> {r['version']}"))
        return 0
    if action == "play":
        if args.budget_usd <= 0:
            raise _UsageError("--budget-usd must be positive")
        try:
            resolved = prompts.resolve(args.store, args.name, tag=args.tag, version=args.version)
        except ValueError as exc:
            raise _UsageError(str(exc)) from None
        models: dict[str, Any] = {}
        for index, spec in enumerate(args.model):
            label, sep, target = spec.partition("=")
            if not sep:
                target, label = spec, f"model-{index + 1}"
            models[label] = _load_model(target)
        try:
            report = prompts.compare_prompts(
                [resolved],
                models,
                args.dataset,
                journal=args.journal,
                budget_usd=args.budget_usd,
            )
        except (OSError, ValueError) as exc:
            raise _UsageError(str(exc)) from None
        if args.out:
            Path(args.out).write_text(
                json.dumps(report, indent=2, ensure_ascii=False, default=str) + "\n", encoding="utf-8"
            )

        def render(o):
            print(
                f"prompt {resolved['name']}@{resolved['id']} over {o['dataset']['name']} ({o['dataset']['cases']} cases)"
            )
            for label, block in o["prompts"].items():
                for case in block["cases"]:
                    if case.get("error"):
                        print(f"{label} {case['case']}: error {case['error']}")
                        continue
                    for model_label, out in case["outputs"].items():
                        print(
                            f"{label} {case['case']} {model_label}: {out.get('status')} - "
                            f"{out.get('output') or out.get('error')}"
                        )

        _emit(report, args.json, render)
        return 0
    raise _UsageError("unknown prompts command")


def cmd_mcp(args: argparse.Namespace) -> int:
    from . import mcp_server

    mcp_server.serve(
        journal=args.journal,
        datasets=args.dataset,
        annotations=args.annotations,
        eval_reports=args.eval_report,
    )
    return 0


# ---------------------------------------------------------------- main


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="jackline", description="Inspect, replay and check Jackline runs.")
    from . import __version__

    parser.add_argument("--version", action="version", version=f"jackline {__version__}")
    parser.add_argument("--journal", default="jackline.db", help="journal file (default: jackline.db)")
    parser.add_argument("--json", action="store_true", help="machine-readable output")
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("runs", help="list runs").set_defaults(fn=cmd_runs)
    p = sub.add_parser("show", help="a run's timeline")
    p.add_argument("run")
    p.set_defaults(fn=cmd_show)
    p = sub.add_parser("explain", help="why a call was allowed or refused")
    p.add_argument("run")
    p.add_argument("call", help="the call's identity, like root#3")
    p.set_defaults(fn=cmd_explain)
    p = sub.add_parser("diff", help="compare two runs effect by effect")
    p.add_argument("run_a")
    p.add_argument("run_b")
    p.add_argument("--journal-b", help="journal for RUN_B (default: --journal)")
    p.set_defaults(fn=cmd_diff)
    p = sub.add_parser("replay", help="replay a run offline")
    p.add_argument("agent", help="module:function")
    p.add_argument("run")
    p.set_defaults(fn=cmd_replay)
    p = sub.add_parser("verify", help="replay every finished run (for CI)")
    p.add_argument("agent", help="module:function")
    p.set_defaults(fn=cmd_verify)
    p = sub.add_parser("saves", help="what the guardrails stopped: refused calls, denials, duplicates prevented")
    p.add_argument("--since", help="only runs started in the last 7d, 24h, 30m, ...")
    p.set_defaults(fn=cmd_saves)
    p = sub.add_parser("snapshot", help="cut a run into a test fixture journal")
    p.add_argument("paths", nargs="+", metavar="[JOURNAL] RUN")
    p.add_argument("--until", metavar="CALL", help="call identity like root#3 to stop after")
    p.add_argument("-o", "--out", required=True, help="new journal file to write")
    p.set_defaults(fn=cmd_snapshot)
    p = sub.add_parser("postmortem", help="analyse a recorded run: timeline, traces, annotations and next steps")
    p.add_argument("run", help="recorded run id")
    p.add_argument("--traces", help="span JSONL file (default: JACKLINE_TRACE_FILE)")
    p.add_argument("--annotations", help="annotation JSONL file (default: <journal>.annotations.jsonl)")
    p.add_argument("--baseline", help="optional earlier run id to compare against")
    p.add_argument("--out", help="write the JSON postmortem report to this file")
    p.set_defaults(fn=cmd_postmortem)
    p = sub.add_parser("sandbox", help="generate/run a hardened coding-agent Docker sandbox")
    sandbox_sub = p.add_subparsers(dest="sandbox_command", required=True)
    sb = sandbox_sub.add_parser("init", help="write compose.yaml, jackline.toml and a workspace directory")
    sb.add_argument("directory", help="sandbox project directory to generate")
    sb.add_argument("--agent-image", default=None, help="agent container image")
    sb.add_argument("--gateway-image", default=None, help="gateway container image")
    sb.add_argument("--repo", help="only host directory mounted into the agent (default: DIR/workspace)")
    sb.add_argument("--workspace", default="/workspace", help="mount point inside the agent (default: /workspace)")
    sb.add_argument("--scope", default="agents/task:1", help="proxy/gateway scope for the agent")
    sb.add_argument("--allow-host", action="append", help="egress host the proxy may reach (repeatable)")
    sb.add_argument("--cpus", type=float, default=2.0)
    sb.add_argument("--memory", default="2g")
    sb.add_argument("--pids-limit", type=int, default=512)
    sb.add_argument("--force", action="store_true", help="overwrite existing generated files")
    sb.set_defaults(fn=cmd_sandbox)
    sb = sandbox_sub.add_parser("up", help="docker compose up the generated sandbox")
    sb.add_argument("directory")
    sb.add_argument("--no-detach", action="store_true", help="run in the foreground")
    sb.set_defaults(fn=cmd_sandbox)
    sb = sandbox_sub.add_parser("down", help="docker compose down the generated sandbox")
    sb.add_argument("directory")
    sb.add_argument("--volumes", action="store_true", help="also remove the journal volume")
    sb.set_defaults(fn=cmd_sandbox)
    p = sub.add_parser("ui", help="local trace and journal devtools UI")
    p.add_argument("--host", default="127.0.0.1", help="bind address (loopback only; default: 127.0.0.1)")
    p.add_argument("--port", type=int, help="port (default: reuse the project port, or pick a free one in 8011-8100)")
    p.add_argument("--traces", help="JSONL span file (default: JACKLINE_TRACE_FILE)")
    p.add_argument("--project", help="project label used to reuse/track ports (default: current directory name)")
    p.add_argument("--annotations", help="annotation JSONL file (default: <journal>.annotations.jsonl)")
    p.add_argument(
        "--eval-report",
        action="append",
        help="JSON eval report (or directory of reports) to show in the Evals tab (repeatable)",
    )
    p.add_argument(
        "--online-eval",
        action="append",
        help="online eval JSONL result file (or directory) to show in the Online evals tab (repeatable)",
    )
    p.add_argument("--agent", help="module:function agent for the local Playground panel (runs live under budget)")
    p.add_argument("--model", help="module:attribute Model override for the Playground panel")
    p.add_argument(
        "--playground-budget-usd",
        type=float,
        help="hard per-playground-run budget in dollars (default: 0.25 / 2 minutes)",
    )
    p.add_argument(
        "--dataset",
        action="append",
        help="JSON/JSONL eval dataset file (or directory of datasets) to show in the Datasets tab (repeatable)",
    )
    p.add_argument("--gateway-url", help="running gateway base URL for the approvals queue (proxied server-side)")
    p.add_argument(
        "--admin-key-env",
        default="JACKLINE_ADMIN_KEY",
        help="env var (or *_FILE) holding the gateway admin key for the approvals proxy (default: JACKLINE_ADMIN_KEY)",
    )
    p.add_argument("--status", action="store_true", help="list active Jackline devtools servers and exit")
    p.add_argument("--stop", action="store_true", help="stop the matching project's devtools server and exit")
    p.set_defaults(fn=cmd_ui)
    p = sub.add_parser("eval", help="run labelled eval cases over recorded runs")
    p.add_argument("cases", help="JSON or JSONL file of cases")
    p.add_argument("--agent", help="module:function to replay each run before checking (optional)")
    p.add_argument("--judge", help="module:function judge(context) -> bool or (bool, reason)")
    p.add_argument("--judge-model", help="module:attribute Model for the built-in LLM-as-judge")
    p.add_argument("--judge-preset", choices=sorted(evals_builtin_names()), help="built-in judge rubric preset")
    p.add_argument("--rubric", help="rubric/system prompt for --judge-model (optional)")
    p.add_argument("--judge-budget-usd", type=float, help="hard per-case budget for --judge-model (default: $0.25)")
    p.add_argument("--out", help="write the JSON eval report to this file")
    p.add_argument("--baseline", help="previous JSON report; fail on regressions")
    p.add_argument(
        "--calibrate", metavar="ANNOTATIONS.jsonl", help="compare judge verdicts with SME labels in annotations"
    )
    p.set_defaults(fn=cmd_eval)
    p = sub.add_parser("gate", help="turnkey CI gate: evals, judge calibration and policy simulation")
    p.add_argument("cases", help="JSON or JSONL file of eval cases")
    p.add_argument("--agent", help="module:function to replay each run before checking (optional)")
    p.add_argument("--judge", help="module:function judge(context) -> bool or (bool, reason)")
    p.add_argument("--judge-model", help="module:attribute Model for the built-in LLM-as-judge")
    p.add_argument("--judge-preset", choices=sorted(evals_builtin_names()), help="built-in judge rubric preset")
    p.add_argument("--rubric", help="rubric/system prompt for --judge-model")
    p.add_argument("--judge-budget-usd", type=float, help="hard per-case budget for --judge-model (default: $0.25)")
    p.add_argument("--baseline", help="previous JSON eval report; fail on regressions")
    p.add_argument("--calibrate", metavar="ANNOTATIONS.jsonl", help="compare judge verdicts with SME labels")
    p.add_argument("--min-kappa", type=float, help="require calibration Cohen kappa >= this value")
    p.add_argument("--min-accuracy", type=float, help="require calibration accuracy >= this value")
    p.add_argument("--policy", help="candidate library policy JSON/YAML to simulate over the journal")
    p.add_argument("--since", help="only simulate runs from the last 7d, 24h, 30m, ...")
    p.add_argument("--max-blocked-runs", type=int, default=0, help="allowed candidate-blocked runs (default: 0)")
    p.add_argument("--out", help="write the JSON gate report to this file")
    p.set_defaults(fn=cmd_gate)
    p = sub.add_parser("rollout-gate", help="gate a candidate eval report against a control report")
    p.add_argument("control", help="control/baseline eval report JSON")
    p.add_argument("candidate", help="candidate eval report JSON")
    p.add_argument("--max-regressions", type=int, default=0, help="allowed pass->fail regressions (default: 0)")
    p.add_argument("--min-delta", type=float, default=0.0, help="minimum pass-rate delta (default: 0)")
    p.add_argument("--min-cases", type=int, default=1, help="minimum cases required in both reports (default: 1)")
    p.add_argument("--label", default="candidate", help="variant label in the comparison (default: candidate)")
    p.add_argument("--out", help="write the JSON rollout gate report to this file")
    p.set_defaults(fn=cmd_rollout_gate)
    p = sub.add_parser("online-evals", help="watch a journal and run sampled online eval guardrails")
    p.add_argument("--rules", required=True, help="online-eval rules JSON file")
    p.add_argument("--out", help="JSONL result store (default: <journal>.online-evals.jsonl)")
    p.add_argument("--judge", help="module:function judge(context) -> bool or (bool, reason)")
    p.add_argument("--judge-model", help="module:attribute Model for the built-in LLM-as-judge")
    p.add_argument("--rubric", help="rubric/system prompt for --judge-model")
    p.add_argument("--judge-preset", choices=sorted(evals_builtin_names()), help="built-in judge rubric preset")
    p.add_argument("--judge-budget-usd", type=float, help="hard per-judged-sample budget (default: $0.25)")
    p.add_argument("--alert-url", help="webhook URL for signed quality_eval_failed/quality_regression alerts")
    p.add_argument(
        "--alert-secret-env",
        default="JACKLINE_ALERT_SECRET",
        help="env var (or *_FILE) holding an HMAC secret for --alert-url (default: JACKLINE_ALERT_SECRET)",
    )
    p.add_argument("--interval", type=float, default=5.0, help="seconds between journal scans (default: 5)")
    p.add_argument("--once", action="store_true", help="evaluate current runs once and exit (1 if any failed)")
    p.set_defaults(fn=cmd_online_evals)
    p = sub.add_parser("dev", help="start the local gateway and DevTools together")
    p.add_argument("--config", default="jackline.toml", help="gateway TOML config (default: jackline.toml)")
    p.add_argument("--gateway-bin", help="path to jackline-gateway (default: JACKLINE_GATEWAY, PATH, or target/)")
    p.add_argument("--ui-port", type=int, help="DevTools loopback port (default: reuse/free port in 8011-8100)")
    p.add_argument("--project", help="DevTools project label (default: current directory name)")
    p.add_argument("--traces", help="trace JSONL file for DevTools")
    p.add_argument("--annotations", help="annotation JSONL file for DevTools")
    p.add_argument("--dataset", action="append", help="eval dataset file/directory for DevTools")
    p.add_argument("--eval-report", action="append", help="eval report file/directory for DevTools")
    p.add_argument("--gateway-url", help="gateway base URL to use/proxy (default: config listen address)")
    p.add_argument("--admin-key-env", help="admin key env var for DevTools approvals proxy")
    p.add_argument("--no-ui", action="store_true", help="start only the gateway (no DevTools server)")
    p.set_defaults(fn=cmd_dev)
    p = sub.add_parser("init", help="scaffold a gateway config, env example and DevTools drawer page")
    p.add_argument("directory", nargs="?", default=".", help="project directory to scaffold (default: .)")
    p.add_argument(
        "--framework", default="generic", help="framework snippet to print (generic, langgraph, strands, ...)"
    )
    p.add_argument("--scope", help="gateway scope (default: agents/<directory name>)")
    p.add_argument("--force", action="store_true", help="overwrite existing scaffold files")
    p.set_defaults(fn=cmd_init)
    p = sub.add_parser(
        "incident", help="run the incident loop: postmortem, annotation, eval dataset and policy simulation"
    )
    p.add_argument("run", help="incident run id")
    p.add_argument("--traces", help="trace JSONL file for the postmortem")
    p.add_argument("--annotations", help="annotation JSONL store (default: <journal>.annotations.jsonl)")
    p.add_argument("--label", help="add an annotation with this label before promotion")
    p.add_argument("--note", default="", help="annotation note")
    p.add_argument("--author", default="local", help="annotation author")
    p.add_argument("--tag", action="append", help="annotation tag (repeatable)")
    p.add_argument("--promote", metavar="OUT.json", help="promote this run's annotations to an eval dataset")
    p.add_argument("--policy", help="candidate library policy JSON/YAML to simulate over the journal")
    p.add_argument("--since", help="only simulate runs from the last 7d, 24h, 30m, ...")
    p.add_argument("--out", help="write the JSON incident loop report to this file")
    p.set_defaults(fn=cmd_incident)
    p = sub.add_parser("annotate", help="add quality feedback to a run or trace span")
    p.add_argument("run", help="run id")
    p.add_argument("--label", required=True, help="short label such as good, bad, unsafe, needs-review")
    p.add_argument("--note", default="", help="optional note")
    p.add_argument("--author", default="local", help="who added the annotation")
    p.add_argument("--span", help="span id to annotate (default: the run itself)")
    p.add_argument("--trace", help="trace id for span annotations")
    p.add_argument("--tag", action="append", help="tag for filtering/promoting annotations (repeatable)")
    p.add_argument("--assignee", help="optional reviewer assigned to this annotation")
    p.add_argument("--annotations", help="annotation JSONL file (default: <journal>.annotations.jsonl)")
    p.set_defaults(fn=cmd_annotate)
    p = sub.add_parser("annotations", help="list or update local quality annotations")
    p.add_argument("--run")
    p.add_argument("--span")
    p.add_argument("--trace")
    p.add_argument("--label")
    p.add_argument("--author")
    p.add_argument("--tag")
    p.add_argument("--status", help="open, in_progress or resolved (filter, or new status with --update)")
    p.add_argument("--assignee", help="filter by assignee, or assign with --update")
    p.add_argument("--update", metavar="ID", help="append a workflow update to this annotation id")
    p.add_argument("--bulk-update", nargs="+", metavar="ID", help="append a workflow update to several annotation ids")
    p.add_argument("--comment", metavar="ID", help="append a comment to this annotation id")
    p.add_argument("--text", help="comment text for --comment")
    p.add_argument(
        "--adjudicate", metavar="ID", help="record a reviewer adjudication (with --label/--note) on this annotation"
    )
    p.add_argument("--agreement", action="store_true", help="compute inter-annotator agreement over binary labels")
    p.add_argument("--actor", help="who performed --update/--bulk-update/--comment (default: local)")
    p.add_argument("--note", help="replace the note with --update")
    p.add_argument("--promote", metavar="OUT.json", help="write matching annotations as an eval dataset")
    p.add_argument("--annotations", help="annotation JSONL file (default: <journal>.annotations.jsonl)")
    p.set_defaults(fn=cmd_annotations)
    p = sub.add_parser("playground", help="re-run an agent with edited prompt/model from a recorded run")
    p.add_argument("run", help="recorded run id")
    p.add_argument("--agent", required=True, help="module:function taking run and the recorded input args")
    p.add_argument("--prompt", help="replacement text for the first user message")
    p.add_argument("--system", help="replacement system prompt for the first LLM call")
    p.add_argument("--model", help="module:attribute Model instance or zero-argument factory")
    p.add_argument("--budget-usd", type=float, help="hard budget for the new run (default: $1 / 2 minutes)")
    p.add_argument("--out-journal", help="write the new run to this journal (required for --save-case)")
    p.add_argument("--save-case", help="append a regression case for the new run to this JSON eval dataset")
    p.set_defaults(fn=cmd_playground)
    p = sub.add_parser("policy", help="inspect and simulate policies")
    policy_sub = p.add_subparsers(dest="policy_command", required=True)
    ps = policy_sub.add_parser("simulate", help="re-evaluate a candidate policy over recorded calls")
    ps.add_argument("--policy", required=True, help="candidate policy (YAML or JSON)")
    ps.add_argument("--since", help="only runs started in the last 7d, 24h, 30m, ...")
    ps.set_defaults(fn=cmd_policy_simulate)
    p = sub.add_parser("check", help="lint agent code for non-determinism and unmediated calls")
    p.add_argument("paths", nargs="+")
    p.set_defaults(fn=cmd_check)
    p = sub.add_parser("prompts", help="versioned prompt registry and dataset prompt playground")
    p.add_argument("--store", default="prompts.json", help="prompt store JSON file (default: prompts.json)")
    psub = p.add_subparsers(dest="prompts_command", required=True)
    q = psub.add_parser("save", help="save a new prompt version")
    q.add_argument("name")
    q.add_argument("--template", help="prompt template text")
    q.add_argument("--template-file", help="read the prompt template from a file")
    q.add_argument("--tag", action="append", default=[], help="tag this version (repeatable, e.g. production)")
    q.add_argument("--note", default="")
    q.add_argument("--author", default="local")
    q.set_defaults(fn=cmd_prompts, prompts_action="save")
    q = psub.add_parser("show", help="resolve a prompt version/tag")
    q.add_argument("name")
    q.add_argument("--tag")
    q.add_argument("--version")
    q.set_defaults(fn=cmd_prompts, prompts_action="show")
    q = psub.add_parser("list", help="list prompt versions and tags")
    q.add_argument("name", nargs="?")
    q.set_defaults(fn=cmd_prompts, prompts_action="list")
    q = psub.add_parser("tag", help="point a tag at an existing version")
    q.add_argument("name")
    q.add_argument("version")
    q.add_argument("tag")
    q.set_defaults(fn=cmd_prompts, prompts_action="tag")
    q = psub.add_parser("play", help="run prompt versions over a dataset with one or more models")
    q.add_argument("name")
    q.add_argument("--dataset", required=True, help="eval dataset file")
    q.add_argument(
        "--model", action="append", required=True, help="module:attr Model, or label=module:attr (repeatable)"
    )
    q.add_argument("--tag", help="prompt tag to resolve (default: production, else latest)")
    q.add_argument("--version", help="prompt version to resolve")
    q.add_argument("--budget-usd", type=float, default=0.25, help="hard per-call budget in dollars (default 0.25)")
    q.add_argument("--out", help="write the JSON report to this file")
    q.set_defaults(fn=cmd_prompts, prompts_action="play")
    p = sub.add_parser("mcp", help="read-only MCP server for runs, datasets, evals and annotations")
    p.add_argument("--dataset", action="append", help="configured dataset file/directory (repeatable)")
    p.add_argument("--annotations", help="annotation JSONL file (default: <journal>.annotations.jsonl)")
    p.add_argument("--eval-report", action="append", help="configured eval report file/directory (repeatable)")
    p.set_defaults(fn=cmd_mcp)
    args = parser.parse_args(argv)
    try:
        # Opening a journal that doesn't exist would create an empty one.
        if args.command == "snapshot":
            source, _ = _snapshot_inputs(args)
            if not Path(source).is_file():
                raise _UsageError(f"no journal at {source} (pass --journal PATH before the command)")
        elif args.command not in ("check", "dev", "init", "rollout-gate", "ui", "annotate", "annotations", "sandbox"):
            for journal in dict.fromkeys([args.journal, getattr(args, "journal_b", None)]):
                if journal and not Path(journal).is_file():
                    raise _UsageError(f"no journal at {journal} (pass --journal PATH before the command)")
        return args.fn(args)
    except (JacklineError, _UsageError) as exc:
        print(f"error: {exc}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
