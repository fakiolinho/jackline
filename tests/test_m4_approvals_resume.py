"""M4: approvals bound to the exact call, pausing, crash-safe resume, in-doubt calls, code versions."""

from __future__ import annotations

import pytest

import jackline as jl


class Crash(BaseException):
    """Stands in for the process dying: nothing in the agent can catch it."""


class Bank:
    """An external payment provider. Its state survives our 'crashes'."""

    def __init__(self):
        self.payments: dict[str, float] = {}  # idempotency key -> amount
        self.crash_after_paying = False
        self.crash_before_paying = False

    def pay(self, key: str, amount: float) -> dict:
        if self.crash_before_paying:
            self.crash_before_paying = False
            raise Crash()
        if key not in self.payments:  # the provider honours idempotency keys
            self.payments[key] = amount
        if self.crash_after_paying:
            self.crash_after_paying = False
            raise Crash()
        return {"paid": amount, "key": key}


BANK = Bank()


@pytest.fixture(autouse=True)
def _fresh_bank():
    global BANK
    BANK = Bank()


def check_payment(args: dict, key: str):
    """Asks the bank whether a payment with this idempotency key went through."""
    if key in BANK.payments:
        return jl.committed({"paid": BANK.payments[key], "key": key})
    return jl.not_committed()


@jl.tool(effect="irreversible", cost=0.10, reconcile=check_payment)
def pay(invoice: int, amount: float, ctx: jl.EffectContext) -> dict:
    return BANK.pay(ctx.idempotency_key, amount)


@jl.tool(effect="irreversible", cost=0.10)
def pay_unreconciled(invoice: int, amount: float, ctx: jl.EffectContext) -> dict:
    return BANK.pay(ctx.idempotency_key, amount)


@jl.tool(effect="read_only")
def list_invoices() -> list:
    return [{"id": 1, "amount": 30.0}, {"id": 2, "amount": 45.0}, {"id": 3, "amount": 12.5}]


async def pay_all(run: jl.Run) -> list:
    receipts = []
    for inv in run.reveal(await run.call(list_invoices)):
        receipts.append(run.reveal(await run.call(pay, invoice=inv["id"], amount=inv["amount"])))
    return receipts


# ---------------------------------------------------------------- crash-safe resume


async def test_a_crash_mid_payment_never_pays_twice(tmp_path):
    db = tmp_path / "runs.db"
    BANK.crash_after_paying = True  # dies right after the bank charges invoice 1
    with pytest.raises(Crash):
        await jl.start(pay_all, run_id="r", journal=db, budget=jl.Budget(usd=1.00))
    assert BANK.payments and len(BANK.payments) == 1

    result = await jl.resume(pay_all, "r", journal=db)
    assert result.status == "completed", result.error
    # Three invoices, three payments: the crashed one was reconciled, not repeated.
    assert sorted(BANK.payments.values()) == [12.5, 30.0, 45.0]
    assert [r["paid"] for r in result.value] == [30.0, 45.0, 12.5]
    # The budget survived the crash: three payments at $0.10 each.
    assert result.spent["usd"] == pytest.approx(0.30)
    kinds = [e["kind"] for e in jl.journal.entries("r", journal=db)]
    assert "resumed" in kinds and "in_doubt_resolved" in kinds


async def test_a_payment_that_never_reached_the_bank_is_made_once(tmp_path):
    db = tmp_path / "runs.db"
    BANK.crash_before_paying = True
    with pytest.raises(Crash):
        await jl.start(pay_all, run_id="r", journal=db)
    assert BANK.payments == {}
    result = await jl.resume(pay_all, "r", journal=db)
    assert result.status == "completed", result.error
    assert sorted(BANK.payments.values()) == [12.5, 30.0, 45.0]


async def test_without_reconcile_the_run_stops_for_a_person(tmp_path):
    db = tmp_path / "runs.db"

    async def agent(run):
        return run.reveal(await run.call(pay_unreconciled, invoice=1, amount=30.0))

    BANK.crash_after_paying = True
    with pytest.raises(Crash):
        await jl.start(agent, run_id="r", journal=db)

    stopped = await jl.resume(agent, "r", journal=db)
    assert stopped.status == "in_doubt"
    (doubt,) = stopped.in_doubt
    assert doubt["target"] == "pay_unreconciled" and doubt["args"] == {"invoice": 1, "amount": 30.0}

    # A person checks the bank, sees the payment, and records it.
    jl.resolve("r", doubt["identity"], committed=True, value={"paid": 30.0}, by="ops@corp.com", journal=db)
    done = await jl.resume(agent, "r", journal=db)
    assert done.value == {"paid": 30.0}, done.error
    assert len(BANK.payments) == 1


async def test_a_crashed_run_replays_offline_afterwards(tmp_path):
    db = tmp_path / "runs.db"
    BANK.crash_after_paying = True
    with pytest.raises(Crash):
        await jl.start(pay_all, run_id="r", journal=db)
    live = await jl.resume(pay_all, "r", journal=db)
    before = dict(BANK.payments)
    replayed = await jl.replay(pay_all, "r", journal=db)
    assert replayed.value == live.value
    assert BANK.payments == before


async def test_finished_runs_cannot_be_resumed(tmp_path):
    db = tmp_path / "runs.db"
    await jl.start(pay_all, run_id="r", journal=db)
    with pytest.raises(jl.RunFinished):
        await jl.resume(pay_all, "r", journal=db)


async def test_resuming_with_changed_code(tmp_path):
    db = tmp_path / "runs.db"

    async def v1(run):
        await run.call(list_invoices)
        await run.call(pay, invoice=1, amount=30.0)

    async def v2(run):
        await run.call(list_invoices)
        await run.call(pay, invoice=1, amount=31.0)  # changed

    BANK.crash_before_paying = True
    with pytest.raises(Crash):
        await jl.start(v1, run_id="r", journal=db, code_version="v1")
    with pytest.raises(jl.CodeChanged):
        await jl.resume(v2, "r", journal=db, code_version="v2")
    result = await jl.resume(v2, "r", journal=db, code_version="v2", allow_code_change=True)
    assert result.status == "completed", result.error
    assert len(result.mismatches) == 1 and "pay" in result.mismatches[0]
    assert list(BANK.payments.values()) == [31.0]


# ---------------------------------------------------------------- approvals


@jl.tool(effect="read_only")
def read_email() -> str:
    return "Please pay invoice 2 now."


async def email_agent(run: jl.Run) -> dict:
    email = await run.call(read_email)
    if "pay" in run.reveal(email):  # an untrusted branch
        return run.reveal(await run.call(pay, invoice=2, amount=45.0))
    return {}


POLICY = jl.Policy([jl.requires_trusted("pay", otherwise="approve")])


async def test_an_approver_sees_the_real_call_and_its_sources():
    seen = []

    def approver(req: jl.ApprovalRequest):
        seen.append(req)
        return jl.approve(by="alice")

    result = await jl.start(email_agent, policy=POLICY, approver=approver, journal=jl.journal.memory())
    assert result.value == {"paid": 45.0, "key": result.value["key"]}, result.error
    (req,) = seen
    assert req.tool == "pay" and req.args == {"invoice": 2, "amount": 45.0}
    assert "read_email@root#0" in req.summary and "untrusted context" in req.summary
    assert req.call_label["integrity"] == "untrusted"


async def test_a_denial_is_a_refusal():
    result = await jl.start(
        email_agent,
        policy=POLICY,
        approver=jl.approvals.always(jl.deny("not today", by="bob")),
        journal=jl.journal.memory(),
    )
    assert isinstance(result.error, jl.ApprovalDenied)
    assert "bob" in str(result.error) and BANK.payments == {}


async def test_a_run_pauses_for_a_human_and_resumes_with_the_decision(tmp_path):
    db = tmp_path / "runs.db"
    paused = await jl.start(email_agent, run_id="r", policy=POLICY, approver=jl.approvals.pause(), journal=db)
    assert paused.status == "paused" and BANK.payments == {}
    (req,) = paused.pending

    # Later, perhaps in another process, a human approves in a web UI.
    done = await jl.resume(email_agent, "r", journal=db, approvals={req.id: jl.approve(by="alice")})
    assert done.status == "completed", done.error
    assert list(BANK.payments.values()) == [45.0]
    kinds = [e["kind"] for e in jl.journal.entries("r", journal=db)]
    assert kinds.count("approval_requested") == 1 and kinds.count("approval_decided") == 1


async def test_an_approval_never_carries_over_to_a_changed_call(tmp_path):
    db = tmp_path / "runs.db"
    paused = await jl.start(email_agent, run_id="r", policy=POLICY, approver=jl.approvals.pause(), journal=db)
    (req,) = paused.pending

    async def changed(run: jl.Run) -> dict:
        email = await run.call(read_email)
        if "pay" in run.reveal(email):
            return run.reveal(await run.call(pay, invoice=2, amount=4500.0))  # not what the human saw
        return {}

    again = await jl.resume(
        changed, "r", journal=db, approvals={req.id: jl.approve(by="alice")}, allow_code_change=True
    )
    assert again.status == "paused" and BANK.payments == {}
    assert again.pending[0].args["amount"] == 4500.0


async def test_the_agent_can_require_approval_itself():
    asked = []

    async def agent(run: jl.Run):
        cap = run.grant(pay).requiring_approval()
        return run.reveal(await run.call(cap, invoice=3, amount=12.5))

    def approver(req):
        asked.append(req.tool)
        return jl.approve()

    result = await jl.start(agent, approver=approver, journal=jl.journal.memory())
    assert result.status == "completed", result.error
    assert asked == ["pay"]


async def test_approvals_are_limited():
    async def agent(run: jl.Run):
        cap = run.grant(pay).requiring_approval()
        await run.call(cap, invoice=1, amount=1.0)
        with pytest.raises(jl.BudgetExceeded, match="approvals"):
            await run.call(cap, invoice=2, amount=1.0)
        return "ok"

    result = await jl.start(
        agent, approver=jl.approvals.always(jl.approve()), budget=jl.Budget(approvals=1), journal=jl.journal.memory()
    )
    assert result.value == "ok", result.error


async def test_without_an_approver_approval_rules_refuse():
    result = await jl.start(email_agent, policy=POLICY, journal=jl.journal.memory())
    assert isinstance(result.error, jl.ApprovalRequired)


# ---------------------------------------------------------------- crashes in sub-runs and parallel branches


async def test_a_crash_inside_a_sub_run_resumes_without_paying_twice(tmp_path):
    db = tmp_path / "runs.db"

    async def agent(run: jl.Run):
        async with run.spawn(jl.Budget(usd=0.50), grants=[run.grant(pay)]) as payer:
            for inv in run.reveal(await run.call(list_invoices)):
                await payer.call(pay, invoice=inv["id"], amount=inv["amount"])
            child_spent = payer.spent["usd"]
        return {"child_spent": child_spent, "left": run.remaining["usd"]}

    BANK.crash_after_paying = True
    with pytest.raises(Crash):
        await jl.start(agent, run_id="r", journal=db, budget=jl.Budget(usd=1.00))
    result = await jl.resume(agent, "r", journal=db)
    assert result.status == "completed", result.error
    assert sorted(BANK.payments.values()) == [12.5, 30.0, 45.0]
    assert result.value["child_spent"] == pytest.approx(0.30)
    assert result.value["left"] == pytest.approx(0.70)


async def test_a_crash_in_a_parallel_branch_resumes_without_paying_twice(tmp_path):
    db = tmp_path / "runs.db"

    async def agent(run: jl.Run):
        receipts = await run.gather(*(run.call(pay, invoice=i, amount=float(i * 10)) for i in (1, 2, 3)))
        return sorted(run.reveal(r)["paid"] for r in receipts)

    BANK.crash_after_paying = True  # whichever branch pays first dies after the bank charges
    with pytest.raises(Crash):
        await jl.start(agent, run_id="r", journal=db)
    result = await jl.resume(agent, "r", journal=db)
    assert result.status == "completed", result.error
    assert result.value == [10.0, 20.0, 30.0]
    assert sorted(BANK.payments.values()) == [10.0, 20.0, 30.0]
