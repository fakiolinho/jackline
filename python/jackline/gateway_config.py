"""Load the native gateway TOML policy/budget line into local library runs.

The gateway remains the source of truth for ``jackline.toml``. This loader maps
the parts that have exact library equivalents (``requires_trusted`` rules,
``allow_tools`` grants and ``[[budget]]`` limits) so local development and
production use the same configuration. Gateway-only features (shell
classification, argument constraints, signed receipts, egress allow-lists and
context-label ``no_flow``) are returned as ``warnings`` instead of being
silently ignored. Map scalar rule patterns to the tightest applicable limits;
daily/rate windows stay gateway-only.
"""

from __future__ import annotations

import tomllib
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

from ._run import Budget
from .policy import Policy, requires_trusted

__all__ = ["GatewayConfig", "load"]


def _glob(pattern: str, text: str) -> bool:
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


@dataclass
class GatewayConfig:
    path: str
    policy_name: str
    policy: Policy
    budget: Budget
    grants: list[str] | None = None
    allow_hosts: list[str] | None = None
    warnings: list[str] = field(default_factory=list)
    scope: str | None = None

    def to_dict(self) -> dict[str, Any]:
        return {
            "path": self.path,
            "policy_name": self.policy_name,
            "policy": self.policy.to_dict(),
            "budget": {
                "usd": self.budget.usd,
                "steps": self.budget.steps,
                "seconds": self.budget.seconds,
                "minutes": self.budget.minutes,
            },
            "grants": self.grants,
            "allow_hosts": self.allow_hosts,
            "warnings": list(self.warnings),
            "scope": self.scope,
        }


def _select_policy(data: dict[str, Any], requested: str | None) -> tuple[str, dict[str, Any]]:
    policies = data.get("policy") or {}
    if not isinstance(policies, dict):
        raise ValueError("gateway config `policy` must be a table")
    if requested:
        if requested not in policies:
            raise ValueError(f"gateway config has no [policy.{requested}]")
        return requested, policies[requested]
    default = data.get("default_policy")
    if isinstance(default, str) and default:
        if default not in policies:
            raise ValueError(f"default_policy `{default}` has no [policy.{default}]")
        return default, policies[default]
    if len(policies) == 1:
        name = next(iter(policies))
        return str(name), policies[name]
    if not policies:
        return "", {}
    raise ValueError("gateway config has several policies and no default_policy; pass policy=...")


def _map_policy(name: str, raw: dict[str, Any]) -> tuple[Policy, list[str] | None, list[str] | None, list[str]]:
    rules: list[dict[str, Any]] = []
    warnings: list[str] = []
    tools = raw.get("tool") or {}
    if not isinstance(tools, dict):
        raise ValueError(f"policy {name}: `tool` must be a table")
    for tool_name, tool_cfg in tools.items():
        if not isinstance(tool_cfg, dict):
            continue
        if tool_cfg.get("requires_trusted"):
            otherwise = "approve" if tool_cfg.get("otherwise") == "approve" else "refuse"
            rules.append(requires_trusted(str(tool_name), otherwise=otherwise))
        if tool_cfg.get("shell"):
            warnings.append(
                f"policy {name}: tool {tool_name} shell rules are gateway-only; "
                "local tool code must enforce them or run through the gateway/sandbox"
            )
        if tool_cfg.get("args"):
            warnings.append(
                f"policy {name}: tool {tool_name} argument constraints are gateway-only; "
                "narrow capabilities or validate arguments in the local tool"
            )
        if tool_cfg.get("requires_receipts"):
            warnings.append(
                f"policy {name}: tool {tool_name} requires gateway completion receipts; "
                "enforce the ordering locally or call through the gateway"
            )
        if tool_cfg.get("output_label"):
            warnings.append(
                f"policy {name}: tool {tool_name} output_label must be declared on the local @tool "
                f"(gateway label: {tool_cfg.get('output_label')!r})"
            )
    no_flow = raw.get("no_flow") or []
    if no_flow:
        warnings.append(
            f"policy {name}: no_flow context-label rules are gateway-only ({len(no_flow)} entries); "
            "use jl.no_flow on labeled values locally or run through the gateway"
        )
    allow_tools = raw.get("allow_tools")
    grants: list[str] | None = None
    if allow_tools is not None:
        if not isinstance(allow_tools, list):
            raise ValueError(f"policy {name}: allow_tools must be a list")
        deny_unlisted = raw.get("deny_unlisted")
        if deny_unlisted is None:
            deny_unlisted = True
        if deny_unlisted:
            grants = [str(t) for t in allow_tools]
        else:
            warnings.append(
                f"policy {name}: allow_tools is informational (deny_unlisted = false); local grants stay unrestricted"
            )
    allow_hosts = raw.get("allow_hosts")
    if allow_hosts is not None and not isinstance(allow_hosts, list):
        raise ValueError(f"policy {name}: allow_hosts must be a list")
    return Policy(rules), grants, ([str(h) for h in allow_hosts] if allow_hosts is not None else None), warnings


def _map_budget(rules: list[Any], scope: str | None) -> tuple[Budget, list[str]]:
    warnings: list[str] = []
    if not rules:
        return Budget(), warnings
    matching: list[dict[str, Any]] = []
    for rule in rules:
        if not isinstance(rule, dict):
            continue
        pattern = rule.get("scope")
        if not isinstance(pattern, str) or not pattern:
            warnings.append("ignoring a [[budget]] rule without `scope`")
            continue
        if scope is None or _glob(pattern, scope):
            matching.append(rule)
    if scope is not None and not matching:
        warnings.append(f"no [[budget]] rule matches scope {scope!r}; local budget is unlimited")
        return Budget(), warnings
    if scope is None and len(rules) > 1:
        warnings.append(
            "no scope given: mapped the tightest limits across all [[budget]] rules; pass scope=... to match one scope path"
        )
    usd_values: list[float] = []
    steps_values: list[int] = []
    seconds_values: list[float] = []
    for rule in matching:
        if isinstance(rule.get("usd"), (int, float)):
            usd_values.append(float(rule["usd"]))
        if rule.get("usd_per_day") is not None:
            warnings.append("usd_per_day budgets are gateway-only and are not mapped to local runs")
        if isinstance(rule.get("steps"), int):
            steps_values.append(int(rule["steps"]))
        if rule.get("calls_per_minute") is not None:
            warnings.append("calls_per_minute rate limits are gateway-only")
        if isinstance(rule.get("seconds"), (int, float)):
            seconds_values.append(float(rule["seconds"]))
    budget = Budget(
        usd=min(usd_values) if usd_values else None,
        steps=min(steps_values) if steps_values else None,
        seconds=min(seconds_values) if seconds_values else None,
    )
    return budget, warnings


def load(
    path: str | Path,
    *,
    policy: str | None = None,
    scope: str | None = None,
) -> GatewayConfig:
    """Load a gateway TOML config for a local library run.

    Selects ``policy`` (or ``default_policy`` / the single policy), maps
    ``requires_trusted`` rules, ``allow_tools`` grants and ``[[budget]]`` limits
    ($, steps, seconds) matching ``scope``, and reports unsupported gateway-only
    features in ``warnings``.
    """
    file = Path(path)
    with file.open("rb") as fh:
        data = tomllib.load(fh)
    name, raw_policy = _select_policy(data, policy)
    mapped_policy, grants, allow_hosts, warnings = _map_policy(name, raw_policy if isinstance(raw_policy, dict) else {})
    budgets = data.get("budget") or []
    if not isinstance(budgets, list):
        raise ValueError("gateway config `budget` must be an array of tables")
    budget, budget_warnings = _map_budget(budgets, scope)
    warnings.extend(budget_warnings)
    return GatewayConfig(
        path=str(file),
        policy_name=name,
        policy=mapped_policy,
        budget=budget,
        grants=grants,
        allow_hosts=allow_hosts,
        warnings=warnings,
        scope=scope,
    )
