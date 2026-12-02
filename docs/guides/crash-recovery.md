# Pause, crash and resume runs

**What you'll do:** pause a run for a human and finish it later in another process, kill a run in the middle of a payment and resume it without paying twice, write a `reconcile` function, and settle a call whose outcome is unknown.

**Prerequisites:**

- The [Quickstart](../getting-started/quickstart.md) done.
- [Approvals](../concepts/approvals.md) and [Resume](../concepts/resume.md) read.
- A journal on disk (a file path), not `jl.journal.memory()`: resuming in another process needs the file.

## How resume works

`jl.resume(agent, run_id, journal=...)` runs your agent function again from the start, with the recorded arguments:

- **Calls that completed** return their recorded results instantly. Budgets continue where they were.
- **A `read_only` or `idempotent` call cut off by a crash** runs again, with the same idempotency key.
- **An `irreversible` call cut off by a crash is never re-run automatically.** Its tool's `reconcile` function is asked whether it went through. Without a clear answer, the run stops with status `in_doubt`.
- **Pending approvals** use the decisions you pass in `approvals=`.

A run can be resumed if it is `paused`, `in_doubt`, or crashed (no end recorded). A finished run raises `jl.RunFinished`.

## Part 1: pause for a human, resume in another process

### 1. Write an agent that needs approval

`refunds.py`. The decision to refund is made by reading untrusted ticket text, so the policy asks a human:

```python
"""refunds.py: an agent that pauses for a human before refunding."""
import jackline as jl


@jl.tool(effect="read_only")
def read_ticket(ticket_id: str) -> dict:
    return {"order_id": "1042", "body": "My order arrived broken, please refund it."}


@jl.tool(effect="read_only", output=jl.trusted())
def get_order(order_id: str) -> dict:
    return {"id": order_id, "total": 42.5}


@jl.tool(effect="irreversible")
def issue_refund(order_id: str, amount: float) -> str:
    return f"refunded ${amount:.2f} on order {order_id}"


POLICY = jl.Policy([jl.requires_trusted("issue_refund", otherwise="approve")])


async def refund_agent(run: jl.Run, ticket_id: str) -> str:
    ticket = await run.call(read_ticket, ticket_id=ticket_id)
    if "refund" in run.reveal(ticket.body):          # untrusted text decides: a human must confirm
        order = await run.call(get_order, order_id="1042")
        return run.reveal(await run.call(issue_refund, order_id=order.id, amount=order.total))
    return "no refund"
```

### 2. Start the run with a pausing approver

`step1_start.py`:

```python
import asyncio
import json
import jackline as jl
from refunds import POLICY, refund_agent

result = asyncio.run(jl.start(
    refund_agent, "T-1",
    run_id="ticket-T-1", journal="runs.db", policy=POLICY,
    approver=jl.approvals.pause(),
))
print(result.status)
req = result.pending[0]
print(req.id)
print(req.summary)
# Hand the request to your review queue: a database row, a Slack message, a ticket.
with open("pending.json", "w") as f:
    json.dump({"run_id": result.run_id, "approval_id": req.id, "summary": req.summary}, f)
```

```console
$ python step1_start.py
paused
root#2
Call `issue_refund` with:
  amount = 42.5    [untrusted, public, from get_order@root#1, read_ticket@root#0]
  order_id = "1042"    [untrusted, public, from get_order@root#1, read_ticket@root#0]
Decided in context: [untrusted, private, from read_ticket@root#0]
Why a human is asked:
  - requires_trusted(issue_refund, otherwise=approve): the decision to call `issue_refund` was made in an untrusted context (untrusted, private, from read_ticket@root#0)
```

The process exits. Nothing was refunded. The journal shows the run waiting:

```console
$ jackline --journal runs.db runs
RUN                          STATUS               CALLS REFUSED      SPENT
ticket-T-1                   paused                   2       0    $0.0000
```

Show your reviewer `req.summary`, `req.args` and `req.arg_labels`. They are written by the kernel from the real call, never by the model. The approval ID is the call's identity (`root#2`).

### 3. Approve later, in another process

`step2_approve.py`, for example in a web handler after the reviewer clicks "approve":

```python
import asyncio
import json
import jackline as jl
from refunds import refund_agent

pending = json.load(open("pending.json"))
result = asyncio.run(jl.resume(
    refund_agent, pending["run_id"], journal="runs.db",
    approvals={pending["approval_id"]: jl.approve(by="alice@corp.com", reason="checked the photos")},
))
print(result.status, result.value)
```

```console
$ python step2_approve.py
completed refunded $42.50 on order 1042
```

The journal records who decided:

```console
$ jackline --journal runs.db show ticket-T-1
   ...
   8  grant_issued        capability 2 for issue_refund
   9  approval_requested  root#2       approval requested for issue_refund
  10  run_ended           ended: paused, spent $0.0000
  11  resumed             resumed (code —)
  12  approval_decided    root#2       approved by alice@corp.com
  13  intent              root#2       tool  issue_refund({"amount": 42.5, "order_id": "1042"})  reserved $0.0000
  14  result              effect 0     → refunded $42.50 on order 1042  cost $0.0000
  ...
  16  run_ended           ended: completed, spent $0.0000
```

Other ways to answer:

- `jl.deny("keep it", by="bob")` in `approvals=`: the call is refused and the agent gets `jl.ApprovalDenied` (`` `delete_branch` was denied by bob: keep it `` in a test).
- No decision for that ID: the run pauses again at the same call, with the same request in `result.pending`.
- `approver=` on `jl.resume`: the approver is asked again, in process.

An approval binds to the exact call. If the code now makes a different call at that point (another amount, say), the old "yes" doesn't apply and the run pauses again with the new request.

## Part 2: crash mid-run and resume

### 4. Make the irreversible tool safe to resume

`payments.py`. Three things make this safe:

- the tool takes `ctx: jl.EffectContext` and passes `ctx.idempotency_key` to the bank, which ignores a repeated key;
- the tool declares `reconcile=`, a function that asks the bank whether a payment with that key exists;
- for the demo, the tool kills the process right after the bank charged, like a power cut.

```python
"""payments.py: an agent that pays invoices."""
import json
import os

import jackline as jl

BANK_FILE = "bank.json"


def bank() -> dict:
    try:
        with open(BANK_FILE) as f:
            return json.load(f)
    except FileNotFoundError:
        return {}


def bank_charge(key: str, invoice: int, amount: float) -> None:
    payments = bank()
    if key not in payments:                      # the bank honours idempotency keys
        payments[key] = {"invoice": invoice, "amount": amount}
        with open(BANK_FILE, "w") as f:
            json.dump(payments, f)


def check_payment(args: dict, idempotency_key: str):
    """Called by jl.resume when a payment was cut off by a crash."""
    p = bank().get(idempotency_key)
    if p is None:
        return jl.not_committed()
    return jl.committed({"paid": p["amount"], "invoice": p["invoice"]})


@jl.tool(effect="read_only", output=jl.trusted())
def list_invoices() -> list:
    return [{"id": 1, "amount": 120.0}, {"id": 2, "amount": 480.0}, {"id": 3, "amount": 75.5}]


@jl.tool(effect="irreversible", reconcile=check_payment)
def pay_invoice(invoice: int, amount: float, ctx: jl.EffectContext) -> dict:
    bank_charge(ctx.idempotency_key, invoice, amount)
    if os.environ.get("CRASH_AFTER_INVOICE") == str(invoice):
        os._exit(1)                               # simulate a power cut
    return {"paid": amount, "invoice": invoice}


async def pay_all(run: jl.Run) -> list:
    paid = []
    for inv in run.reveal(await run.call(list_invoices)):
        receipt = await run.call(pay_invoice, invoice=inv["id"], amount=inv["amount"])
        paid.append(run.reveal(receipt)["invoice"])
    return paid
```

`reconcile(args, idempotency_key)` receives the call's arguments and its key. It returns:

| Return | Meaning | What resume does |
|---|---|---|
| `jl.committed(value)` | It happened; `value` is what the tool would have returned. | Records `value` as the result and moves on. |
| `jl.not_committed()` | It didn't happen. | Runs the call again, with the same idempotency key. |
| `jl.unknown()` | Can't tell. | Stops with status `in_doubt` for a person. |

### 5. Start, and crash

`start.py`:

```python
import asyncio
import jackline as jl
from payments import pay_all

asyncio.run(jl.start(pay_all, run_id="invoices-2026-12", journal="runs.db", code_version="v1"))
```

```console
$ CRASH_AFTER_INVOICE=2 python start.py; echo "exit code $?"
exit code 1
$ cat bank.json
{"9670f2f92d69f32f9541d877ae1d4803": {"invoice": 1, "amount": 120.0}, "e292be1935ff6dc83360f873af66b038": {"invoice": 2, "amount": 480.0}}
$ jackline --journal runs.db runs
RUN                          STATUS               CALLS REFUSED      SPENT
invoices-2026-12             crashed or running       3       0          —
```

The bank charged invoice 2, but the journal ends with the intent for it and no result:

```console
$ jackline --journal runs.db show invoices-2026-12
   ...
   6  intent              root#1       tool  pay_invoice({"amount": 120.0, "invoice": 1})  reserved $0.0000
   7  result              effect 1     → {"invoice": 1, "paid": 120.0}  cost $0.0000
   8  reveal              host read a value → context now includes [untrusted, from list_invoices@root#0, pay_invoice@root#1]
   9  intent              root#2       tool  pay_invoice({"amount": 480.0, "invoice": 2})  reserved $0.0000
```

### 6. Resume

`resume.py`:

```python
import asyncio
import jackline as jl
from payments import pay_all, bank

result = asyncio.run(jl.resume(pay_all, "invoices-2026-12", journal="runs.db", code_version="v1"))
print(result.status, result.value)
print("bank:", sorted(p["invoice"] for p in bank().values()))
```

```console
$ python resume.py
completed [1, 2, 3]
bank: [1, 2, 3]
```

Three invoices, three payments, no duplicate. The journal shows how:

```console
$ jackline --journal runs.db show invoices-2026-12
   ...
   9  intent              root#2       tool  pay_invoice({"amount": 480.0, "invoice": 2})  reserved $0.0000
  10  resumed             resumed (code v1)
  11  in_doubt_resolved   root#2       in-doubt call settled: it happened (reconcile)
  12  result              effect 2     → {"invoice": 2, "paid": 480.0}  cost $0.0000
  13  reveal              host read a value → context now includes [untrusted, from list_invoices@root#0, pay_invoice@root#1, pay_invoice@root#2]
  14  intent              root#3       tool  pay_invoice({"amount": 75.5, "invoice": 3})  reserved $0.0000
  15  result              effect 0     → {"invoice": 3, "paid": 75.5}  cost $0.0000
  16  reveal              host read a value → context now includes [untrusted, from list_invoices@root#0, pay_invoice@root#1, pay_invoice@root#2, pay_invoice@root#3]
  17  run_ended           ended: completed, spent $0.0000
```

Invoice 1 came from the journal, invoice 2 was settled by asking the bank, and only invoice 3 was paid after the resume. Running `resume.py` again raises `jl.RunFinished`:

```text
run `invoices-2026-12` already finished with status `completed`; only paused, in-doubt or crashed runs can be resumed
```

## Part 3: settle an in-doubt call by hand

### 7. A tool without `reconcile`

Not every provider can answer "did this go through?". Without `reconcile`, or when it returns `jl.unknown()`, resume stops:

```python
"""wire.py: an irreversible tool with no reconcile function."""
import os
import jackline as jl


@jl.tool(effect="irreversible")
def send_wire(account: str, amount: float, ctx: jl.EffectContext) -> dict:
    if os.environ.get("CRASH"):
        os._exit(1)
    return {"wire_id": "w-1", "amount": amount}


async def wire_agent(run: jl.Run) -> dict:
    return run.reveal(await run.call(send_wire, account="GB-123", amount=900.0))
```

`wire_steps.py` runs each step in its own process:

```python
import asyncio, sys
import jackline as jl
from wire import wire_agent

step = sys.argv[1]
if step == "start":
    asyncio.run(jl.start(wire_agent, run_id="wire-1", journal="wire.db"))
elif step == "resume":
    result = asyncio.run(jl.resume(wire_agent, "wire-1", journal="wire.db"))
    print(result.status, result.value)
    for call in result.in_doubt:
        print(call["identity"], call["target"], call["args"], call["idempotency_key"])
elif step == "resolve":
    jl.resolve("wire-1", "root#0", committed=True, value={"wire_id": "w-1", "amount": 900.0},
               by="ops@corp.com", journal="wire.db")
```

Crash during `send_wire`, then resume:

```console
$ CRASH=1 python wire_steps.py start; echo "exit $?"
exit 1
$ python wire_steps.py resume
in_doubt None
root#0 send_wire {'account': 'GB-123', 'amount': 900.0} ef7c853fe93736bf73d337f39dc833b6
```

Each entry of `result.in_doubt` has `identity`, `target`, `args`, `idempotency_key` and `status`. `jackline runs` lists the run as `in_doubt`.

### 8. Check, then resolve

A person checks with the provider, using the idempotency key, then records the answer with `jl.resolve` (the `resolve` step above):

```console
$ python wire_steps.py resolve
```

- `committed=True, value=...`: it happened. The next resume uses `value` as the call's result.
- `committed=False`: it didn't. The next resume runs the call again, with the same idempotency key.

Then resume:

```console
$ python wire_steps.py resume
completed {'amount': 900.0, 'wire_id': 'w-1'}
```

```console
$ jackline --journal wire.db show wire-1
   0  run_started         started (no budget; code —)
   1  grant_issued        capability 0 for send_wire
   2  intent              root#0       tool  send_wire({"account": "GB-123", "amount": 900.0})  reserved $0.0000
   3  resumed             resumed (code —)
   4  run_ended           ended: in_doubt, spent $0.0000 — in doubt: send_wire at root#0
   5  in_doubt_resolved   root#0       in-doubt call settled: it happened (ops@corp.com)
   6  result              effect 0     → {"amount": 900.0, "wire_id": "w-1"}  cost $0.0000
   7  resumed             resumed (code —)
   8  run_ended           ended: completed, spent $0.0000
```

The wire was sent once, and the record says who settled it.

## Part 4: code changes between crash and resume

Pass `code_version=` to both `jl.start` and `jl.resume` (`"git"` records the current commit). If they differ, resume refuses:

```text
CodeChanged: run `w` was recorded with code v1, but this is v2; resume with allow_code_change=True to continue anyway
```

With `allow_code_change=True`, completed calls that still match are reused. Calls that no longer match are run live, never paired with a stale result, and listed in `result.mismatches`.

## What can go wrong

- **Resuming from a different working directory or journal path.** The journal path is a file name; a wrong path opens a new, empty journal and fails with `jl.RunNotFound`.
- **Non-deterministic agent code.** Resume re-runs your function and matches calls by position. `time.time()` or `random` in the agent can make it take another path, which shows up as a divergence. Use `run.now()` and `run.random()`.
- **A tool that ignores the idempotency key.** `not_committed` and idempotent re-runs rely on the provider deduplicating by key. If it doesn't, a re-run can repeat the effect.
- **A `reconcile` that guesses.** Return `jl.unknown()` when you can't tell. `committed` with an invented value, or `not_committed` for a payment that went through, defeats the protection.
- **An approval that "expired" but still worked.** `jl.Budget(approval_ttl=...)` expires requests decided by an in-process approver (`ApprovalExpired`). In testing, a decision passed through `jl.resume(approvals=...)` after the TTL was still accepted. Don't rely on the TTL for paused runs; compare `req.expires_at` (seconds since the epoch) with the current time yourself before resuming.
- **`effect 0` after a resume in `jackline show`.** Effect numbers restart after a resume, so an effect ID can repeat in one run, and `jackline explain RUN root#0` may list an extra result from after the resume. Use the call identity (`root#3`) and the sequence number, not the effect ID, when reading a resumed run.
