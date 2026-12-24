"""M4 demo: a real crash mid-payment, a resume, and a budget stop, with zero duplicate payments.

The agent pays invoices in a child process, which is killed (os._exit) right
after the bank charges the second invoice: no cleanup, no exception handling,
exactly like a power cut. The parent then resumes the run.

Runs without an API key.

    python examples/m4_crash_resume_demo.py
"""

import asyncio
import json
import os
import subprocess
import sys
import tempfile

import jackline as jl

if hasattr(sys.stdout, "reconfigure"):
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")

INVOICES = [
    {"id": 1, "vendor": "Acme Paper", "amount": 120.00},
    {"id": 2, "vendor": "Globex Cloud", "amount": 480.00},
    {"id": 3, "vendor": "Initech Repairs", "amount": 75.50},
    {"id": 4, "vendor": "Umbrella Couriers", "amount": 30.00},
    {"id": 5, "vendor": "Hooli Ads", "amount": 990.00},
]
WORKDIR = sys.argv[2] if len(sys.argv) > 2 else None


# ---------------------------------------------------------------- a bank that survives crashes


def bank_path() -> str:
    return os.path.join(WORKDIR, "bank.json")


def bank() -> dict:
    try:
        with open(bank_path()) as f:
            return json.load(f)
    except FileNotFoundError:
        return {}


def bank_charge(key: str, invoice: int, amount: float) -> None:
    payments = bank()
    if key not in payments:  # the bank honours idempotency keys
        payments[key] = {"invoice": invoice, "amount": amount}
        with open(bank_path(), "w") as f:
            json.dump(payments, f)
            f.flush()
            os.fsync(f.fileno())


# ---------------------------------------------------------------- the agent


def reconcile(args: dict, idempotency_key: str):
    """After a crash: ask the bank whether this payment went through."""
    p = bank().get(idempotency_key)
    return jl.committed({"paid": p["amount"], "invoice": p["invoice"]}) if p else jl.not_committed()


@jl.tool(effect="read_only")
def list_invoices() -> list:
    return INVOICES


@jl.tool(effect="irreversible", cost=0.10, reconcile=reconcile)
def pay_invoice(invoice: int, amount: float, ctx: jl.EffectContext) -> dict:
    """Charges the bank. Each call also costs $0.10 in API fees."""
    bank_charge(ctx.idempotency_key, invoice, amount)
    if os.environ.get("CRASH_AFTER_INVOICE") == str(invoice):
        os._exit(1)  # the process dies right here, after the money moved
    return {"paid": amount, "invoice": invoice}


async def pay_invoices(run: jl.Run) -> dict:
    paid = []
    for inv in run.reveal(await run.call(list_invoices)):
        try:
            receipt = await run.call(pay_invoice, invoice=inv["id"], amount=inv["amount"])
        except jl.BudgetExceeded as stop:
            return {"paid": paid, "stopped": stop.message}
        paid.append(run.reveal(receipt)["invoice"])
    return {"paid": paid, "stopped": None}


# ---------------------------------------------------------------- the two processes

JOURNAL = lambda: os.path.join(WORKDIR, "runs.db")  # noqa: E731
BUDGET = jl.Budget(usd=0.35)  # room for three payments' fees


async def child() -> None:
    await jl.start(pay_invoices, run_id="invoices", journal=JOURNAL(), budget=BUDGET, code_version="v1")


async def parent() -> None:
    global WORKDIR
    WORKDIR = tempfile.mkdtemp()

    print("1. Paying invoices in a child process that will be killed mid-payment…")
    env = {**os.environ, "CRASH_AFTER_INVOICE": "2"}
    proc = subprocess.run([sys.executable, __file__, "child", WORKDIR], env=env)
    print(f"   child exited with code {proc.returncode} (killed, no cleanup)")
    print(
        f"   bank now shows: {sorted(p['invoice'] for p in bank().values())}  ← invoice 2 was charged before the crash"
    )
    tail = jl.journal.entries("invoices", journal=JOURNAL())[-2:]
    print(f"   journal ends with: {[(e['kind'], e.get('target', '')) for e in tail]}  ← intent, no result\n")

    print("2. Resuming in this process…")
    result = await jl.resume(pay_invoices, "invoices", journal=JOURNAL(), code_version="v1")
    print(f"   status: {result.status}")
    print(f"   invoices paid by the run, before and after the crash: {result.value['paid']}")
    print(f"   stopped because: {result.value['stopped']}")
    print(f"   fees spent: ${result.spent['usd']:.2f} of ${BUDGET.usd:.2f}\n")

    payments = sorted(p["invoice"] for p in bank().values())
    print(f"3. The bank: {len(payments)} payments for invoices {payments}")
    duplicates = len(payments) - len(set(payments))
    print(f"   duplicate payments: {duplicates}")
    assert duplicates == 0 and payments == [1, 2, 3]

    kinds = [e["kind"] for e in jl.journal.entries("invoices", journal=JOURNAL())]
    print(
        f"\n4. Journal: {len(kinds)} entries, including {kinds.count('resumed')} resume and "
        f"{kinds.count('in_doubt_resolved')} in-doubt payment settled by asking the bank"
    )
    replayed = await jl.replay(pay_invoices, "invoices", journal=JOURNAL())
    print(f"   offline replay of the whole run, crash included: same result = {replayed.value == result.value}")


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "child":
        asyncio.run(child())
    else:
        asyncio.run(parent())
