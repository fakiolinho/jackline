"""Tests for the policy simulator (prototype).

The simulator reads a journal and re-evaluates a candidate policy without
calling a model or a tool. These tests cover the three rules, the glob
language, the coverage report, and one real journal written by the kernel.
"""

from __future__ import annotations

import jackline as jl
from jackline.simulate import _glob, format_report, simulate, simulate_runs

TRUSTED = {"integrity": "trusted", "readers": {"kind": "public"}, "tags": [], "sources": []}
UNTRUSTED = {
    "integrity": "untrusted",
    "readers": {"kind": "public"},
    "tags": [],
    "sources": ["read_email@root#0"],
}
SECRET = {
    "integrity": "trusted",
    "readers": {"kind": "only", "principals": ["alice@corp.com"]},
    "tags": ["secret:payroll"],
    "sources": ["get_doc@root#0"],
}


def intent(tool: str, label: dict, args: dict | None = None, arg_labels: dict | None = None, seq: int = 0) -> dict:
    entry = {
        "kind": "intent",
        "effect_kind": "tool",
        "target": tool,
        "call_label": label,
        "args": args or {"x": 1},
        "identity": {"task_path": "root", "seq": seq},
    }
    if arg_labels is not None:
        entry["arg_labels"] = arg_labels
    return entry


def run(*calls: dict, policy: list | None = None, run_id: str = "r1") -> tuple[str, list[dict]]:
    return (
        run_id,
        [{"kind": "run_started", "started_at_ms": 1, "policy": {"rules": policy or []}}, *calls],
    )


def test_strict_policy_blocks_an_untrusted_call():
    out = simulate_runs(jl.Policy([jl.requires_trusted("issue_refund")]), [run(intent("issue_refund", UNTRUSTED))])
    assert out["evaluated"] == 1
    assert out["candidate"] == {"allow": 0, "approval": 0, "refuse": 1}
    assert out["runs_blocked"] == 1
    assert out["top_reasons"][0]["rule"] == "requires_trusted(issue_refund)"


def test_otherwise_approve_reports_approval_not_refusal():
    policy = jl.Policy([jl.requires_trusted("issue_refund", otherwise="approve")])
    out = simulate_runs(policy, [run(intent("issue_refund", UNTRUSTED))])
    assert out["candidate"] == {"allow": 0, "approval": 1, "refuse": 0}
    assert out["runs_need_human"] == 1


def test_a_trusted_call_is_allowed():
    out = simulate_runs(jl.Policy([jl.requires_trusted("issue_refund")]), [run(intent("issue_refund", TRUSTED))])
    assert out["candidate"] == {"allow": 1, "approval": 0, "refuse": 0}
    assert out["runs_complete"] == 1


def test_argument_rule_without_labels_is_skipped_not_guessed():
    policy = jl.Policy([jl.requires_trusted("issue_refund", args=["amount"])])
    out = simulate_runs(policy, [run(intent("issue_refund", TRUSTED, args={"amount": 42}))])
    assert out["evaluated"] == 0
    assert out["candidate"] == {"allow": 0, "approval": 0, "refuse": 0}
    assert any("needs the label of `amount`" in reason for reason in out["skipped"])


def test_argument_rule_with_labels_can_refuse():
    policy = jl.Policy([jl.requires_trusted("issue_refund", args=["amount"])])
    call = intent("issue_refund", TRUSTED, args={"amount": 5000}, arg_labels={"amount": UNTRUSTED})
    out = simulate_runs(policy, [run(call)])
    assert out["candidate"]["refuse"] == 1


def test_no_flow_blocks_a_secret_to_an_external_reader():
    policy = jl.Policy([jl.no_flow("secret:*", into=["send_email.*"], destination="to")])
    call = intent(
        "send_email",
        TRUSTED,
        args={"to": "eve@evil.net", "body": "payroll"},
        arg_labels={"to": TRUSTED, "body": SECRET},
    )
    out = simulate_runs(policy, [run(call)])
    assert out["candidate"]["refuse"] == 1
    assert "secret:payroll" in out["top_reasons"][0]["why"]


def test_no_flow_allows_the_named_reader():
    policy = jl.Policy([jl.no_flow("secret:*", into=["send_email.*"], destination="to")])
    call = intent(
        "send_email",
        TRUSTED,
        args={"to": "alice@corp.com", "body": "payroll"},
        arg_labels={"to": TRUSTED, "body": SECRET},
    )
    out = simulate_runs(policy, [run(call)])
    assert out["candidate"]["allow"] == 1


def test_typed_extraction_label_needs_the_explicit_opt_in():
    typed = {
        "integrity": "untrusted_typed",
        "readers": {"kind": "only", "principals": []},
        "tags": [],
        "sources": ["mock:extract@root#1"],
    }
    call = intent("add_to_cart", typed)
    strict = simulate_runs(jl.Policy([jl.requires_trusted("add_to_cart")]), [run(call)])
    assert strict["candidate"]["refuse"] == 1
    opt_in_policy = jl.requires_trusted("add_to_cart", allow_untrusted_typed=True)
    opt_in = simulate_runs(jl.Policy([opt_in_policy]), [run(call)])
    assert opt_in["candidate"]["allow"] == 1
    assert (
        "allow_untrusted_typed"
        in simulate_runs(jl.Policy([opt_in_policy]), [run(intent("add_to_cart", UNTRUSTED))])["top_reasons"][0]["rule"]
    )


def test_glob_language_matches_the_kernel():
    assert _glob("send_*.*", "send_email.body")
    assert _glob("mcp:github/*", "mcp:github/create_issue")
    assert not _glob("delete_*", "undelete_user")
    assert not _glob("a?c", "abc")  # no single-character wildcard
    assert not _glob("a[b]c", "abc")  # no character classes


def test_recorded_policy_is_reproduced():
    policy = [jl.requires_trusted("issue_refund")]
    out = simulate_runs(jl.Policy(policy), [run(intent("issue_refund", TRUSTED), policy=policy)])
    assert out["recorded_policy"] == {"reproduced": 1, "mismatched": 0, "unevaluable": 0}


def test_a_mismatch_is_reported():
    # Recorded under a permissive policy, then simulated with a strict one.
    strict = [jl.requires_trusted("issue_refund")]
    out = simulate_runs(jl.Policy(strict), [run(intent("issue_refund", UNTRUSTED), policy=strict)])
    assert out["recorded_policy"]["mismatched"] == 1


async def test_simulate_reads_a_real_journal(tmp_path):
    @jl.tool(effect="read_only", output=jl.untrusted())
    def read_email() -> dict:
        return {"body": "please refund this order"}

    @jl.tool(effect="irreversible")
    def refund() -> str:
        return "refunded"

    async def agent(run: jl.Run) -> str:
        email = await run.call(read_email)
        if "refund" in run.reveal(email.body):
            return run.reveal(await run.call(refund))
        return "nothing"

    journal = str(tmp_path / "runs.db")
    await jl.start(agent, journal=journal, run_id="r1")

    out = simulate(jl.Policy([jl.requires_trusted("refund")]), journal)
    assert out["runs"] == 1
    # Both tool calls are evaluated: read_email is allowed, refund is refused.
    assert out["evaluated"] == 2
    assert out["candidate"]["allow"] == 1
    assert out["candidate"]["refuse"] == 1
    assert out["runs_blocked"] == 1


def test_gateway_runs_are_skipped_not_counted_as_library_runs():
    entries = [
        {"kind": "run_started", "started_at_ms": 1, "input": {"gateway": True}},
        {"kind": "intent", "effect_kind": "gateway_call", "target": "responses:gpt-test", "args": {}},
    ]
    out = simulate_runs(jl.Policy([]), [("gw-1", entries)])
    assert out["runs"] == 0
    assert out["skipped_gateway_runs"] == 1
    report = format_report(out)
    assert "skipped 1 gateway runs" in report
