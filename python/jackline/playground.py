"""Prompt playground: run an agent from a recorded run's input with edited
prompts and/or a different model adapter, under a hard budget, and compare the
new run with the original. Results can be saved as eval regression cases.
"""

from __future__ import annotations

import asyncio
import json
import uuid
from collections.abc import Callable
from pathlib import Path
from typing import Any

from . import _jackline
from . import _run as _runner
from . import journal as _journal
from ._run import Budget, Model
from .policy import Policy

__all__ = ["run", "run_async", "save_case"]


def _input_args(entries: list[dict[str, Any]]) -> list[Any]:
    if not entries:
        raise ValueError("run has no entries")
    started = entries[0]
    inp = started.get("input") or {}
    if isinstance(inp, dict) and isinstance(inp.get("args"), list):
        return list(inp["args"])
    return []


def _run_summary(entries: list[dict[str, Any]]) -> dict[str, Any]:
    ended = [e for e in entries if e.get("kind") == "run_ended"]
    status = ended[-1].get("status") if ended else "running"
    output = ended[-1].get("output") if ended else None
    spent = ended[-1].get("spent") if ended else {}
    llm = [
        {
            "identity": f"{e['identity']['task_path']}#{e['identity']['seq']}",
            "target": e.get("target"),
            "args": e.get("args"),
        }
        for e in entries
        if e.get("kind") == "intent" and e.get("effect_kind") == "llm"
    ]
    tools = [e.get("target") for e in entries if e.get("kind") == "intent" and e.get("effect_kind") == "tool"]
    return {"status": status, "output": output, "spent": spent, "llm_calls": llm, "tools": tools}


async def run_async(
    agent: Callable[..., Any],
    run_id: str,
    *,
    journal: Any = "jackline.db",
    prompt: str | None = None,
    system: str | None = None,
    model: Model | None = None,
    budget: Budget | None = None,
    out_journal: str | Path | None = None,
    new_run_id: str | None = None,
) -> dict[str, Any]:
    """Re-run an agent with edited prompt/system/model from a recorded run.

    The original run's recorded input args, policy and grants are reused. The
    new run has a hard default budget of $1/2 minutes unless ``budget`` is
    supplied. With no ``out_journal`` the new run lives in an in-memory journal.
    """
    if model is not None and not isinstance(model, Model):
        raise TypeError("model must be a jackline.Model instance")
    source_entries = _journal.entries(run_id, journal=journal)
    args = _input_args(source_entries)
    started = source_entries[0]
    policy_data = started.get("policy")
    if policy_data is None:
        policy = None
    elif isinstance(policy_data, dict) and isinstance(policy_data.get("rules", []), list):
        rules = policy_data.get("rules", [])
        policy = Policy(list(rules)) if rules else None
    else:
        raise ValueError("recorded run has a malformed policy snapshot; refusing to replay without it")
    grants = started.get("allowed_tools")
    new_id = new_run_id or f"{run_id}-playground-{uuid.uuid4().hex[:6]}"
    target_kernel = _runner._open(out_journal) if out_journal is not None else _jackline.Kernel.memory()
    applied = False

    def hook(
        original_model: Model, messages: list[dict[str, Any]], options: dict[str, Any]
    ) -> tuple[Model, list[dict[str, Any]], dict[str, Any]]:
        nonlocal applied
        chosen_model = model if model is not None else original_model
        new_messages = list(messages)
        if not applied:
            applied = True
            if system is not None:
                while new_messages and new_messages[0].get("role") == "system":
                    new_messages.pop(0)
                new_messages.insert(0, {"role": "system", "content": system})
            if prompt is not None:
                if new_messages and new_messages[-1].get("role") == "user":
                    new_messages[-1] = {**new_messages[-1], "content": prompt}
                else:
                    new_messages.append({"role": "user", "content": prompt})
        return chosen_model, new_messages, options

    token = _runner._llm_hook.set(hook)
    try:
        result = await _runner.start(
            agent,
            *args,
            run_id=new_id,
            journal=target_kernel,
            budget=budget or Budget(usd=1.0, minutes=2),
            policy=policy,
            grants=grants,
        )
    finally:
        _runner._llm_hook.reset(token)
    new_entries = _journal.entries(new_id, journal=target_kernel)
    old = _run_summary(source_entries)
    new = _run_summary(new_entries)
    return {
        "source_run_id": run_id,
        "new_run_id": new_id,
        "status": result.status,
        "error": None if result.error is None else f"{type(result.error).__name__}: {result.error}",
        "value": result.value,
        "spent": result.spent,
        "prompt": prompt,
        "system": system,
        "model": model.target if model is not None else None,
        "old": old,
        "new": new,
        "changed": {
            "status": old["status"] != new["status"],
            "output": old["output"] != new["output"],
            "llm_calls": len(old["llm_calls"]) != len(new["llm_calls"]),
        },
        "out_journal": str(out_journal) if out_journal is not None else None,
    }


def run(
    agent: Callable[..., Any],
    run_id: str,
    *,
    journal: Any = "jackline.db",
    prompt: str | None = None,
    system: str | None = None,
    model: Model | None = None,
    budget: Budget | None = None,
    out_journal: str | Path | None = None,
    new_run_id: str | None = None,
) -> dict[str, Any]:
    """Synchronous wrapper around :func:`run_async` for CLI/scripts."""
    return asyncio.run(
        run_async(
            agent,
            run_id,
            journal=journal,
            prompt=prompt,
            system=system,
            model=model,
            budget=budget,
            out_journal=out_journal,
            new_run_id=new_run_id,
        )
    )


def save_case(path: str | Path, report: dict[str, Any]) -> dict[str, Any]:
    """Append a regression case for the playground run to a JSON eval dataset."""
    file = Path(path)
    if file.is_file():
        data = json.loads(file.read_text(encoding="utf-8"))
        if isinstance(data, list):
            dataset = {"name": file.stem, "cases": data}
        elif isinstance(data, dict):
            dataset = data
        else:
            raise ValueError("eval dataset must be a JSON list or object with cases")
    else:
        dataset = {"name": file.stem, "cases": []}
    cases = dataset.setdefault("cases", [])
    if not isinstance(cases, list):
        raise ValueError("eval dataset cases must be a list")
    case = {
        "id": report["new_run_id"],
        "run_id": report["new_run_id"],
        "expect": {
            "status": report["status"],
            "tools_include": report["new"].get("tools", []),
        },
    }
    cases.append(case)
    file.parent.mkdir(parents=True, exist_ok=True)
    file.write_text(json.dumps(dataset, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
    return case
