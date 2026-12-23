# Approvals

Some calls should only happen after a person says yes. In Jackline, an approval is bound to one exact call: the human sees a description the kernel wrote from the real arguments and their sources, and their "yes" covers that call and nothing else. This page shows how calls come to need approval, how to answer in-process or pause the run for later, what the approver sees, and the limits.

## An example first

An agent reads an email and pays an invoice if the email asks for it. The policy says payments decided in an untrusted context need a human:

```python
import jackline as jl

@jl.tool(effect="read_only")
def read_email() -> dict:
    """Read the latest email."""
    return {"from": "billing@vendor.example", "body": "Invoice 7 is due: please pay $45 to account 12-3456."}

@jl.tool(effect="irreversible")
def pay(account: str, amount: float) -> str:
    """Pay an account."""
    return f"paid ${amount:.2f} to {account}"

POLICY = jl.Policy([jl.requires_trusted("pay", otherwise="approve")])

async def email_agent(run: jl.Run) -> str:
    email = await run.call(read_email)
    if "please pay" in run.reveal(email.body):     # the email decides: untrusted context
        return run.reveal(await run.call(pay, account="12-3456", amount=45.0))
    return "nothing to do"

def approver(req: jl.ApprovalRequest):
    print("id:", req.id, "| tool:", req.tool, "| args:", req.args)
    print(req.summary)
    return jl.approve(by="alice@corp.example", reason="matches invoice 7")

r = await jl.start(email_agent, policy=POLICY, approver=approver, journal="appr.db", run_id="a1")
print("->", r.status, r.value)
```

```text
id: root#1 | tool: pay | args: {'account': '12-3456', 'amount': 45.0}
Call `pay` with:
  account = "12-3456"    [untrusted, private, from read_email@root#0]
  amount = 45.0    [untrusted, private, from read_email@root#0]
Decided in context: [untrusted, private, from read_email@root#0]
Why a human is asked:
  - requires_trusted(pay, otherwise=approve): the decision to call `pay` was made in an untrusted context (untrusted, private, from read_email@root#0)

-> completed paid $45.00 to 12-3456
```

The summary was written by the kernel from the real call. It shows each argument's label and source, and which rule asked for a human. Note that `account` and `amount` are constants in the code, yet they are marked untrusted and "from read_email": the code read the email before deciding, so the email influenced them. See [Labels and policy](labels-and-policy.md#the-context-label).

## When a call needs approval

A call needs a human when:

- a policy rule asks for one: `jl.requires_trusted(..., otherwise="approve")` or `jl.approve_if_untrusted(...)`; or
- your code asks for one, with `capability.requiring_approval()`:

```python
cap = run.grant(pay).requiring_approval()
await run.call(cap, account="12-3456", amount=45.0)
```

In the summary, a code-requested approval appears as `approval=required: the agent's code asked for a human's approval`.

If a refusing rule and an approval rule both fire, the refusal wins. Approval can't override a capability limit or a budget either: those are checked first.

## Answering: the approver

Pass `approver=` to `jl.start` (or `jl.resume`). It is called with a `jl.ApprovalRequest` whenever a call needs a human, and may be sync or async. It returns one of:

| Return | Effect |
|---|---|
| `jl.approve(by=..., reason=...)` | The call runs. Single use: it covers only this call. |
| `jl.deny(reason, by=...)` | The call is refused with `jl.ApprovalDenied`. |
| `jl.pause()` | The run stops with status `"paused"`, to continue later. |

```python
r = await jl.start(email_agent, policy=POLICY,
                   approver=lambda req: jl.deny("not on the vendor list", by="bob"),
                   journal=jl.journal.memory())
print(type(r.error).__name__, ":", r.error)
# ApprovalDenied : `pay` was denied by bob: not on the vendor list
```

Without an approver, a call that needs approval is refused with `jl.ApprovalRequired`. `jl.approvals.always(decision)` is an approver that always gives the same answer, for tests.

### What the approver sees

| Field | Contents |
|---|---|
| `id` | The request's ID (the call's identity, such as `root#1`). Use it to resume a paused run. |
| `tool`, `args` | The exact call. |
| `summary` | Kernel-written text: the arguments with their labels and sources, the context, and the rules that fired. |
| `arg_labels` | Each argument's full label. |
| `call_label` | The run's context label when the call was decided. |
| `findings` | The rules that asked for approval, as data. |
| `digest` | A hash of the call, its labels, run ID and capability; the decision is bound to it. |
| `expires_at` | When the request lapses (Unix time). |

The model's own account of what it is doing is never used to describe the call. A model that has read an attacker's text can narrate anything; the summary shows what will actually happen.

## Pausing for a human

Real approvals take minutes or days, and the process that asked may be gone by the time someone answers. `jl.approvals.pause()` is an approver that stops the run:

```python
paused = await jl.start(email_agent, policy=POLICY, approver=jl.approvals.pause(),
                        journal="appr4.db", run_id="p1")
paused.status                  # "paused"
request = paused.pending[0]    # store request.id and show request.summary to a person
```

The run's state is already in the journal, including the waiting call's budget reservation, which stays held. Later, from any process, continue with the decision:

```python
done = await jl.resume(email_agent, "p1", journal="appr4.db",
                       approvals={request.id: jl.approve(by="alice")})
```

`jl.resume` re-runs the agent from the start. Completed calls return their recorded results, and the decision is delivered at the matching call. See step 5 of the [Tutorial](../getting-started/tutorial.md#step-5-a-human-approves-large-refunds) for a full run, and [Resume](resume.md) for how re-running works.

## An approval covers one exact call

The decision is bound to the call's digest, which covers the tool, its arguments and their labels, the capability and the run. If anything changed between the request and the resume, the old "yes" doesn't apply and the run asks again:

```python
async def changed_agent(run: jl.Run) -> str:
    email = await run.call(read_email)
    if "please pay" in run.reveal(email.body):
        return run.reveal(await run.call(pay, account="99-9999", amount=4500.0))  # not what the human saw
    return "nothing to do"

again = await jl.resume(changed_agent, "p1", journal="appr4.db", allow_code_change=True,
                        approvals={request.id: jl.approve(by="alice")})
print(again.status, again.pending[0].args)
```

```text
paused {'account': '99-9999', 'amount': 4500.0}
```

An approval is single-use. It doesn't make later calls to the same tool approved, and it doesn't change any label: approving a call isn't an endorsement of its data.

## Limits on asking

Every request reaches a person, and people stop reading after the tenth one. Two budget fields bound this:

```python
async def capped(run: jl.Run):
    cap = run.grant(pay).requiring_approval()
    await run.call(cap, account="12-3456", amount=1.0)
    await run.call(cap, account="12-3456", amount=2.0)

r = await jl.start(capped, approver=lambda req: jl.approve(), budget=jl.Budget(approvals=1),
                   journal=jl.journal.memory())
print(type(r.error).__name__, ":", r.error)
# BudgetExceeded : `pay` needs a human's approval, but this run has used all 1 of its approvals
```

- `jl.Budget(approvals=n)` limits how many times a run may ask.
- `jl.Budget(approval_ttl=seconds)` sets how long a request stays valid (default 24 hours). An approver that answers after that gets `jl.ApprovalExpired`.

The expiry also holds for paused runs. A decision passed to `jl.resume(approvals=...)` after the request's `expires_at` is refused with `jl.ApprovalExpired`, and the call doesn't run. If a paused request expires and is resumed with no decision for it, the human is asked again with a new request and a new expiry.

Label-based policies can send a large share of legitimate work to approval. Measure your approval rate, and use verifiers and `run.endorse` to make routine cases trusted so that people only see the unusual ones.

## The journal

Every request and decision is journaled, with who decided and why:

```text
   6  approval_requested  root#1       approval requested for pay
   7  approval_decided    root#1       approved by alice@corp.example
   8  intent              root#1       tool  pay({"account": "12-3456", "amount": 45.0})  reserved $0.0000
   9  result              effect 1     → paid $45.00 to 12-3456  cost $0.0000
```

`jackline explain RUN root#1` prints the summary the approver saw. In replay, recorded decisions are returned and no approver is called.

## Approvals in front of the gateway

The same exact-call idea works at the HTTP boundary without the library. If an agent talks to the model through `jackline-gateway`, add `otherwise = "approve"` to a `requires_trusted` tool rule and configure an `[approvals]` webhook:

```toml
[policy.support.tool.refund_order]
requires_trusted = true
otherwise = "approve"

[approvals]
webhook_url = "http://127.0.0.1:18999/approve"
webhook_secret_env = "JACKLINE_APPROVAL_SECRET"
timeout_seconds = 60
```

When the model asks for `refund_order` after untrusted text is in context, the gateway holds the tool-call events in the provider response, sends the webhook the exact tool, arguments, run, scope, context labels and a BLAKE3 digest binding them, and waits. The webhook must answer `{"decision": "approve" | "deny", "digest": "<same digest>", "by": "...", "reason": "..."}`. On `approve`, the framework receives the original tool call unchanged and runs it once; on deny, timeout, disconnect or a wrong digest, the call is replaced by refusal text and never reaches the tool. The decision is single-use, never cached, recorded in `tool_detail.approval` in the gateway journal, and shadow mode records `would_block_flow` without calling the webhook. The gateway doesn't run the tool; it gates the release of the tool call.

Differences from the library flow:

- The gateway holds a live HTTP request; pending requests persist in its journal's `approvals` table, but a live HTTP response does not survive a gateway restart. An approved exact call can be consumed by retrying the request after restart, and admins can decide pending requests with `jackline-gateway approvals list|approve|deny` (or `GET /jackline/v1/admin/approvals` and `POST /jackline/v1/admin/approvals/{id}/{approve,deny}`).
- The library's approver sees per-argument labels and sources; the gateway sends the call's exact arguments and its context labels, which is coarser.
- Webhook responses are HMAC-SHA256 signed and verified when `webhook_secret_env` is set; a missing or invalid signature is denied.
- Framework code still needs no change: LangGraph, Strands and every other HTTP client get the same approval behavior.

`examples/approvals/webhook.py` is a local webhook (approve, deny or prompt in the terminal) for trying it; the [policy guide](../guides/policy.md#1-support-agent-with-a-human-approval) has the full contract.

## Related

- [Labels and policy](labels-and-policy.md): the rules that ask for approval.
- [Resume](resume.md): how a paused run continues.
- [Security model](../security-model.md)
