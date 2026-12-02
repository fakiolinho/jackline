# How Jackline works

This page explains the one idea everything else in Jackline is built on: your agent's code proposes every effect, a Rust kernel checks, labels and records it, and only then does your program execute it. You'll learn what the kernel checks and in what order, the four promises that come out of that, and the limits of what a library can promise.

## An example first

Take the agent from the [Quickstart](../getting-started/quickstart.md):

```python
async def support_agent(run: jl.Run, order_id: str) -> str:
    order = await run.call(lookup_order, order_id=order_id)
    reply = await run.llm(model, [jl.system("Answer the customer in one sentence."), jl.user(order)])
    return run.reveal(reply.text)
```

When it calls `run.call(lookup_order, order_id="1042")`, the function `lookup_order` doesn't run straight away. Jackline first describes the call as plain data (an *effect*: kind, target, arguments, worst-case cost) and **proposes** it to the kernel. The kernel decides. If the answer is yes, it writes an *intent* entry to the journal, and only then does Python run `lookup_order`. When the tool returns, Python **completes** the effect, and the kernel stores the result with its label, settles the budget and writes a *result* entry.

`run.call` gives you back a **handle**: a reference to the result, held by the kernel with its label, rather than the result itself.

## The effect protocol

```mermaid
sequenceDiagram
    participant A as Agent code
    participant K as Rust kernel
    participant J as Journal
    participant W as Outside world
    A->>K: propose(effect)
    K->>K: capability, policy, budget
    alt refused
        K->>J: refused (with the reason)
        K-->>A: raise Refused
    else needs a human
        K->>J: approval requested
        K-->>A: ask the approver
    end
    K->>J: intent (durable, before execution)
    K-->>A: allowed
    A->>W: execute (LLM call, tool, MCP)
    W-->>A: result
    A->>K: complete(result)
    K->>J: result, labels, actual cost
    K-->>A: handle
```

The kernel never does network I/O. It decides; your Python process acts. That split is deliberate: your model clients, tools and MCP sessions live in Python, with your credentials and retries, and the kernel stays a small, deterministic state machine that is easy to test and to replay.

Every effect passes through the same checks, in this order:

1. **Capability.** Does the run hold a capability for this tool, and is the call inside its limits? See [Capabilities](capabilities.md).
2. **Policy.** Do the labels of the call and its arguments satisfy every rule? See [Labels and policy](labels-and-policy.md).
3. **Budget.** Does the call's worst-case cost fit in what's left? It is reserved now. See [Budgets](budgets.md).
4. **Approval,** if a rule or your code asks for one. See [Approvals](approvals.md).
5. **Intent** written to the journal, durably.
6. **Execution,** by your Python process.
7. **Result** recorded, labels attached, budget settled.

A refusal at any step means nothing ran and nothing was charged. Refusals are journaled too.

## Effects

An effect is anything that touches the outside world or isn't deterministic:

| Effect | How your agent makes it |
|---|---|
| LLM call | `run.llm(model, messages)`, or `run.agent(...)` for a tool-using loop |
| Tool call | `run.call(tool_or_capability, **kwargs)` |
| Clock, randomness | `run.now()`, `run.random()`, `run.uuid()` |
| Parallel calls | `run.gather(...)` |
| Sub-agent | `run.spawn(budget, grants=[...])` |
| Human approval | through the `approver` you pass to `jl.start` |

Clock reads and random numbers are recorded so that replays see the same values. Anything your code does outside `run` is invisible to Jackline.

## The four promises

For every effect that goes through it, Jackline promises that it is:

**Budgeted.** Each call reserves its worst-case cost in money, tokens, steps and time before it runs, and is refused if that doesn't fit. A run can't spend more than its budget, and a sub-agent can't spend more than its slice. This holds as long as the price table is right, the provider honours `max_tokens`, and tools declare what they cost. [Budgets](budgets.md)

**Permission-checked.** A tool can only be called through a capability the run was given. Capabilities can only be narrowed, never widened, and sub-agents get only what they are handed. A tool name in a model's output does nothing on its own. [Capabilities](capabilities.md)

**Policy-checked on data flow.** Every value carries a label: trusted or untrusted, who may read it, and tags like `secret:payroll`. Labels follow data through tools and model calls. A declarative policy, checked on every tool call, stops untrusted data from causing or choosing a consequential call, and stops tagged data from flowing where it mustn't. This holds whatever the model does, under the conditions in [Labels and policy](labels-and-policy.md). Calls that need a person go to an [approval](approvals.md) bound to the exact call.

**Journaled.** Every effect is written to a hash-chained journal before it runs and after it completes. That gives you an audit trail, offline [replay](journal-and-replay.md) with zero external calls, and [crash-safe resume](resume.md) that never repeats an irreversible call automatically.

The precise statements, with their conditions and how each is tested, are in the [security model](../security-model.md).

## Handles

The data-flow promise needs one thing from you: values come back as handles, and you read them explicitly. Suppose `lookup_order` returns `{"id": "1042", "total": 42.5}`:

```python
order = await run.call(lookup_order, order_id="1042")
order            # <jackline.Handle value#0 (use run.reveal() to read)>
order.total      # <jackline.Handle value#0['total'] (use run.reveal() to read)>
run.reveal(order.total)   # 42.5, and the run now carries that field's label
```

You can pass handles into prompts and tool arguments without reading them, and their labels travel with them. Reading a handle with `run.reveal` is journaled and raises the run's *context label*, because your code may now be steered by what it read. Using a handle as if it were a plain value (`str(handle)`, `if handle:`) raises `jl.HandleMisuse`. This is how a library can track what host code does with untrusted text. [Labels and policy](labels-and-policy.md) covers it in full.

## What Jackline is not

Jackline is a library inside your process. That sets hard limits, and it's better to know them up front.

!!! warning "Effects that bypass Jackline aren't covered"
    Jackline can't stop your own code from calling an API, opening a socket or writing a file directly. Every promise on this page covers *mediated* effects only: the ones that go through `run`. `jackline check` flags common bypasses (direct HTTP calls, `time.time()`, model SDK calls inside agent functions), but it's a best-effort lint, not a sandbox. If you need isolation from the agent's own code, run it in a separate sandboxed process.

It also doesn't:

- **Make the model correct.** It bounds what a wrong or manipulated model can *do*, not what it *says*. Text shown to a user can still be shaped by an injection.
- **Make the model immune to injection.** An injection can still choose among calls your policy allows, or chain allowed calls into something you didn't anticipate.
- **Undo the world.** A sent email stays sent. Jackline prevents duplicates and records what happened.
- **Hide everything.** Confidentiality covers explicit flows of values into tool arguments. Whether a call happens, how often and in what order can still leak information.
- **Let every task through.** Strict labels refuse legitimate work too. Expect a strict policy to complete roughly half the tasks an undefended agent would, unless you add verifiers, endorsements and approvals. See [Benchmarks](../benchmarks.md).
- **Know costs it can't see.** A tool that charges money but declares no `cost` is outside the budget.

Jackline is an early alpha. The API may change, and it isn't ready for production use.

## Where to go next

- [Journal and replay](journal-and-replay.md)
- [Budgets](budgets.md)
- [Labels and policy](labels-and-policy.md)
- [Capabilities](capabilities.md)
- [Approvals](approvals.md)
- [Resume](resume.md)
- [Glossary](../glossary.md)
