"""Loading gateway TOML policy/budget into local library runs."""

from __future__ import annotations

import json
import subprocess
import sys

import jackline as jl

CONFIG = """
default_policy = "coding"

[policy.coding]
allow_tools = ["lookup", "pay"]
allow_hosts = ["pypi.org", "github.com"]
no_flow = [["secret:*", "pay"]]

[policy.coding.tool.pay]
requires_trusted = true

[policy.coding.tool.run_shell]
shell = { command = "command", allow = ["read_only"] }

[[budget]]
scope = "agents/task:*"
usd = 5.0
seconds = 3600
steps = 40

[[budget]]
scope = "agents/task:special"
usd = 1.0
steps = 5
"""


def test_gateway_config_maps_policy_budget_grants_and_warnings(tmp_path):
    path = tmp_path / "jackline.toml"
    path.write_text(CONFIG)
    cfg = jl.gateway_config.load(path, scope="agents/task:1")
    assert cfg.policy_name == "coding"
    assert cfg.policy.rules == [
        jl.requires_trusted("pay", otherwise="refuse", args=None),
    ]
    assert cfg.grants == ["lookup", "pay"]
    assert cfg.allow_hosts == ["pypi.org", "github.com"]
    assert cfg.budget.usd == 5.0 and cfg.budget.steps == 40 and cfg.budget.seconds == 3600
    assert any("shell rules are gateway-only" in w for w in cfg.warnings)
    assert any("no_flow context-label rules are gateway-only" in w for w in cfg.warnings)
    data = cfg.to_dict()
    assert data["policy"]["rules"][0]["tools"] == ["pay"]
    assert data["budget"]["usd"] == 5.0 and data["scope"] == "agents/task:1"

    special = jl.gateway_config.load(path, scope="agents/task:special")
    assert special.budget.usd == 1.0 and special.budget.steps == 5

    # No scope: tightest limits across rules + warning.
    across = jl.gateway_config.load(path)
    assert across.budget.usd == 1.0 and across.budget.steps == 5
    assert any("no scope given" in w for w in across.warnings)
    # A scope with no matching budget gets an unlimited local budget and warning.
    none = jl.gateway_config.load(path, scope="other/scope:1")
    assert none.budget.usd is None and none.budget.steps is None
    assert any("no [[budget]] rule matches" in w for w in none.warnings)

    # Policy.load recognises gateway TOML too (used by policy simulate).
    mapped = jl.Policy.load(path)
    assert mapped.rules == cfg.policy.rules

    # Multiple policies need an explicit choice.
    multi = tmp_path / "multi.toml"
    multi.write_text('[policy.a]\nallow_tools = ["x"]\n[policy.b]\nallow_tools = ["y"]\n')
    try:
        jl.gateway_config.load(multi)
        raise AssertionError("ambiguous policy should fail")
    except ValueError:
        pass
    chosen = jl.gateway_config.load(multi, policy="b")
    assert chosen.policy_name == "b" and chosen.grants == ["y"]


async def test_gateway_config_policy_and_budget_run_locally(tmp_path):
    path = tmp_path / "jackline.toml"
    path.write_text(CONFIG)
    cfg = jl.gateway_config.load(path, scope="agents/task:1")

    @jl.tool(effect="read_only")
    def lookup(q: str) -> str:
        return "Please pay me."

    @jl.tool(effect="irreversible")
    def pay(amount: float) -> str:
        return "paid"

    async def agent(run):
        run.reveal(await run.call(lookup, q="x"))
        return run.reveal(await run.call(pay, amount=5))

    db = tmp_path / "runs.db"
    result = await jl.start(
        agent,
        journal=db,
        budget=cfg.budget,
        policy=cfg.policy,
        grants=cfg.grants,
    )
    assert result.status == "failed"
    entries = jl.journal.entries(result.run_id, journal=db)
    assert any(e.get("kind") == "refused" for e in entries)
    started = entries[0]
    expected_rules = [dict(rule, allow_untrusted_typed=False) for rule in cfg.policy.rules]
    assert started["policy"]["rules"] == expected_rules
    assert started["allowed_tools"] == ["lookup", "pay"]
    assert started["budget"]["limits"]["usd_micros"] == 5_000_000
    assert started["budget"]["limits"]["steps"] == 40

    # A tool outside allow_tools cannot be granted.
    @jl.tool(effect="read_only")
    def other_tool() -> str:
        return "x"

    async def bad(run):
        return run.reveal(await run.call(other_tool))

    blocked = await jl.start(bad, journal=db, grants=cfg.grants, budget=cfg.budget)
    assert blocked.status == "failed"

    # policy simulate accepts the gateway TOML directly.
    proc = subprocess.run(
        [
            sys.executable,
            "-m",
            "jackline.cli",
            "--journal",
            str(db),
            "--json",
            "policy",
            "simulate",
            "--policy",
            str(path),
        ],
        capture_output=True,
        text=True,
        cwd=tmp_path,
    )
    assert proc.returncode == 0, proc.stdout + proc.stderr
    report = json.loads(proc.stdout)
    assert "candidate" in report and "runs" in report
