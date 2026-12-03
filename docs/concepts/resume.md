# Resume

Processes die: deploys, out-of-memory kills, power cuts. When an agent dies halfway through, Jackline lets you continue it without repeating work and, above all, without repeating a payment or an email. This page shows a crash in the middle of a payment and the resume that follows, explains what happens to each kind of call that was cut off, and covers in-doubt calls, `reconcile`, `jl.resolve` and code versions.

## An example first

An agent pays three invoices. The process dies right after the bank charges the second one, before the tool returns:

```python
import asyncio
import jackline as jl

BANK = {}             # idempotency key -> amount; survives our "crash"
CRASH_ON = {2}        # invoice ids that kill the process right after the charge


class Crash(BaseException):
    """Stands in for the process dying (kill -9, power cut). Nothing can catch it."""


def check_payment(args: dict, idempotency_key: str):
    """Asked by jl.resume after a crash: did this payment go through?"""
    if idempotency_key in BANK:
        return jl.committed({"paid": BANK[idempotency_key], "invoice": args["invoice"]})
    return jl.not_committed()


@jl.tool(effect="read_only")
def list_invoices() -> list:
    return [{"id": 1, "amount": 120.0}, {"id": 2, "amount": 480.0}, {"id": 3, "amount": 75.5}]


@jl.tool(effect="irreversible", cost=0.10, reconcile=check_payment)
def pay_invoice(invoice: int, amount: float, ctx: jl.EffectContext) -> dict:
    """Charge the bank. Each call also costs $0.10 in API fees."""
    BANK.setdefault(ctx.idempotency_key, amount)     # the bank honours idempotency keys
    if invoice in CRASH_ON:
        CRASH_ON.discard(invoice)
        raise Crash()                                # dies after the money moved
    return {"paid": amount, "invoice": invoice}


async def pay_all(run: jl.Run) -> list:
    paid = []
    for inv in run.reveal(await run.call(list_invoices)):
        receipt = await run.call(pay_invoice, invoice=inv["id"], amount=inv["amount"])
        paid.append(run.reveal(receipt)["invoice"])
    return paid


async def main():
    try:
        await jl.start(pay_all, run_id="invoices", journal="pay.db",
                       budget=jl.Budget(usd=1.00), code_version="v1")
    except Crash:
        print("crashed; bank has", len(BANK), "payments")
    print([(e["kind"], e.get("target", "")) for e in jl.journal.entries("invoices", journal="pay.db")][-2:])

    result = await jl.resume(pay_all, "invoices", journal="pay.db", code_version="v1")
    print(result.status, result.value, result.spent)
    print("bank:", sorted(BANK.values()))

asyncio.run(main())
```

```text
crashed; bank has 2 payments
[('reveal', ''), ('intent', 'pay_invoice')]
completed [1, 2, 3] {'usd': 0.3, 'input_tokens': 0, 'output_tokens': 0, 'steps': 4}
bank: [75.5, 120.0, 480.0]
```

The journal ended with an intent for the second payment and no result: Jackline knew that call was in flight. On resume, invoice 1's payment returned its recorded result without running. For invoice 2, Jackline didn't re-run the payment; it asked `check_payment`, which found it at the bank, and used that as the result. Invoice 3 was paid normally. Three invoices, three payments, no duplicates, and the budget continued where it left off: $0.30 in fees for three payments.

The `Crash` exception here stands in for a real process death in a single script. The repository's `examples/m4_crash_resume_demo.py` does the same with a real `os._exit` in a child process, then resumes in the parent.

## How resume works

`jl.resume(agent, run_id, journal=...)` runs your agent function again from the start, with the recorded arguments. As it goes:

- **Completed calls** return their recorded results instantly. They never run twice.
- **Calls that were cut off** by the crash (an intent with no result) are handled by the tool's effect class, below.
- **New calls** after that point run live, with all the usual checks.
- **Budgets** continue with exactly what was left. Resuming never refills a budget.
- The run is appended to the same journal, which records a `resumed` entry.

Because the agent runs again, it must be deterministic given its recorded results: the same rules as for [replay](journal-and-replay.md). Use `run.now()`, `run.random()`, `run.uuid()` and `run.gather()`.

A run can be resumed if it crashed, [paused for an approval](approvals.md#pausing-for-a-human), or stopped in doubt. A run that completed or failed raises `jl.RunFinished`:

```text
RunFinished: run `invoices` already finished with status `completed`; only paused, in-doubt or crashed runs can be resumed
```

## Effect classes

Every tool declares what is safe to do if a call has to be repeated:

| `effect=` | Example | A call cut off by a crash is... |
|---|---|---|
| `"read_only"` | search, fetch a page | run again. |
| `"idempotent"` | set a status, upsert a record | run again with the **same idempotency key**. |
| `"irreversible"` (default) | send an email, charge a card | **never run again automatically**. It is *in doubt*. |

Irreversible is the default because it is the safe assumption. Declare a tool `read_only` or `idempotent` only when repeating it really is harmless.

Tools that take a parameter annotated `jl.EffectContext` receive the call's identity and idempotency key. The key is derived from the call's identity, so the same logical call gets the same key after a crash:

```python
@jl.tool(effect="idempotent")
def close_ticket(ticket_id: str, ctx: jl.EffectContext) -> str:
    helpdesk.close(ticket_id, idempotency_key=ctx.idempotency_key)
    return "closed"
```

Pass the key to any provider that supports idempotency keys. Then even a repeated request is harmless at the provider's end.

## In-doubt calls

An irreversible call with an intent but no result may or may not have happened. Jackline won't guess. On resume it asks the tool's `reconcile` function, if it has one:

```python
def check_payment(args: dict, idempotency_key: str):
    if bank.has_payment(idempotency_key):
        return jl.committed(receipt)     # it happened; use this as the call's result
    return jl.not_committed()            # it didn't happen; it may run again, with the same key
    # or: return jl.unknown()            # can't tell; stop for a person
```

`reconcile` receives the call's recorded arguments and its idempotency key. It may be sync or async. Its answer is journaled as an `in_doubt_resolved` entry. Only `not_committed` lets the call run again.

Without `reconcile`, or if it returns `jl.unknown()`, the run stops with status `"in_doubt"` for a person to settle:

```python
@jl.tool(effect="irreversible")          # no reconcile
def send_wire(account: str, amount: float, ctx: jl.EffectContext) -> dict:
    ...

stopped = await jl.resume(agent, "wire", journal="wire.db")
print(stopped.status)
doubt = stopped.in_doubt[0]
print({k: doubt[k] for k in ("identity", "target", "args", "idempotency_key")})
```

```text
in_doubt
{'identity': 'root#0', 'target': 'send_wire', 'args': {'account': 'DE89...', 'amount': 900.0}, 'idempotency_key': '4e20497fa9360fab172492469f55f6a2'}
```

A person checks with the bank, then records the answer with `jl.resolve`, and resumes:

```python
# A person checks the bank's dashboard, finds the wire, and records it.
jl.resolve("wire", doubt["identity"], committed=True, value={"wired": 900.0},
           by="ops@corp.example", journal="wire.db")
done = await jl.resume(agent, "wire", journal="wire.db")
print(done.status, done.value, "payments at the bank:", len(BANK))
```

```text
completed {'wired': 900.0} payments at the bank: 1
```

`committed=True` makes `value` the call's result. `committed=False` lets the call run again on the next resume, with the same idempotency key. Either way, who decided is journaled.

!!! note "The model isn't asked again"
    Recorded model calls are reused on resume like any other completed call. The model doesn't get a chance to write a slightly different request after a crash, which would come with a different idempotency key and pay twice.

## Code versions

If you deploy a fix while a run is paused or crashed, the resumed code may make different calls than the recorded ones. Record a code version when you start, and pass it when you resume:

```python
await jl.start(agent, run_id="cv", journal="cv.db", code_version="v1")
await jl.resume(agent, "cv", journal="cv.db", code_version="v2")
```

```text
CodeChanged: run `cv` was recorded with code v1, but this is v2; resume with allow_code_change=True to continue anyway
```

`code_version="git"` records the current commit (`git rev-parse HEAD`). If the versions differ, resuming is refused with `jl.CodeChanged`. With `allow_code_change=True`, it continues: a recorded call is reused only if it still matches exactly (same identity and same arguments). Calls that no longer match are listed in `result.mismatches`. A mismatched call runs live, unless the recorded call at its position was irreversible and may have happened (see below):

```text
mismatch: at root#1: `pay_invoice` was called with different arguments
  recorded: {"amount":120.0,"invoice":1}
  this run: {"amount":144.0,"invoice":1}
mismatch: at root#2: `pay_invoice` was called with different arguments
  recorded: {"amount":480.0,"invoice":2}
  this run: {"amount":576.0,"invoice":2}
```

`allow_code_change=True` never runs a changed call in place of an irreversible one that may have happened:

- **The recorded irreversible call completed.** The resume stops with `jl.Divergence`, and nothing runs in its place. Running the new call could charge the same invoice twice. Resume with the code that recorded the run, or start a new run.
- **The recorded irreversible call is in doubt** (the crash cut it off). Its tool's `reconcile` is asked about the *recorded* call, with its recorded arguments and idempotency key. If it went through, the resume stops with `jl.Divergence`. If it didn't, the changed call runs. Without an answer, the run stops with status `"in_doubt"`, and `jl.resolve` settles it as usual.
- **The recorded call was read-only or idempotent**, was refused, or was settled as not committed. The changed call runs live.

Pass `ctx.idempotency_key` to every provider that accepts one: a mismatched call keeps the key of its call identity.

Without `code_version`, nothing is compared. Recorded calls still have to match their arguments to be reused; a changed call at a recorded identity is reported as a divergence.

## Crashes inside sub-runs and parallel branches

Calls are matched by identity, which includes the task path, so resume works the same inside `run.spawn` sub-runs and `run.gather` branches: completed calls are reused, the cut-off call is reconciled, and the sub-run's budget slice continues where it was.

## What resume can't do

- **Undo anything.** A charge that went through stays charged; resume makes sure it isn't charged twice.
- **Cover calls outside Jackline.** A payment your code makes directly isn't journaled, so resume can't know about it.
- **Fix non-deterministic code.** If your agent decides differently on the second run (because it read the clock directly, for example), recorded calls won't match.
- **Be more accurate than `reconcile`.** If `reconcile` says `not_committed` for a payment that went through, the call runs again. When in doubt, return `jl.unknown()` and let a person decide.

## Related

- [Crash recovery guide](../guides/crash-recovery.md): running resume in production.
- [Journal and replay](journal-and-replay.md)
- [Approvals](approvals.md): pausing for a human uses the same mechanism.
