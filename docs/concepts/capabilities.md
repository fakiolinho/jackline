# Capabilities

A capability is permission to call one tool, possibly with limits: how many calls, which argument values, for how long. Every tool call in Jackline goes through one, and capabilities can only be narrowed, never widened. This page shows how runs get capabilities, how to narrow them, how sub-agents receive only what you hand them, and how MCP tools are pinned.

## An example first

```python
import jackline as jl

@jl.tool(effect="read_only")
def search(query: str) -> list:
    """Search the knowledge base."""
    return [f"result for {query}"]

@jl.tool(effect="idempotent")
def write_file(path: str, text: str) -> str:
    return f"wrote {path}"

@jl.tool(effect="irreversible")
def delete_file(path: str) -> str:
    return f"deleted {path}"

async def show(label, coro):
    try:
        await coro
        print(f"{label}: ok")
    except jl.Refused as e:
        print(f"{label}: {type(e).__name__}: {e}")

async def agent(run: jl.Run):
    writes = run.grant(write_file).narrow(max_calls=2, args={"path": jl.prefix("/tmp/reports/")})
    await show("write in folder", run.call(writes, path="/tmp/reports/q3.md", text="..."))
    await show("write elsewhere", run.call(writes, path="/etc/passwd", text="..."))
    # Narrowing again can't widen: the parent's prefix and max_calls still apply.
    wider = writes.narrow(args={"path": jl.prefix("/")})
    await show("wider child", run.call(wider, path="/etc/passwd", text="..."))
    await show("second write", run.call(writes, path="/tmp/reports/q4.md", text="..."))
    await show("third write", run.call(writes, path="/tmp/reports/q5.md", text="..."))
    await show("not granted", run.call(delete_file, path="/tmp/reports/q3.md"))
    return "done"

await jl.start(agent, grants=[search, write_file, "read_*"], journal=jl.journal.memory())
```

```text
write in folder: ok
write elsewhere: CapabilityError: `write_file` can't be called: argument `path` = "/etc/passwd" must be starting with "/tmp/reports/"
wider child: CapabilityError: `write_file` can't be called: argument `path` = "/etc/passwd" must be starting with "/tmp/reports/"
second write: ok
third write: CapabilityError: `write_file` can't be called: its capability allows 2 calls and they've been used
not granted: CapabilityError: `delete_file` isn't among this run's grants; granting new tools mid-run needs an approval (M4)
```

## Which tools a run may use

`jl.start(grants=[...])` lists the tools a run may use at all. Entries are tools or name patterns with `*` wildcards, such as `"read_*"`. If you leave `grants` out, the run may use any tool declared with `@jl.tool`. For anything beyond a prototype, list them.

A tool outside the grants can't be called, by your code or by a model. A tool name in a model's output does nothing unless the run holds a matching capability.

!!! note
    The refusal message for a tool outside the grants mentions an approval. There is currently no API to widen a run's grants mid-run, with or without an approval: list every tool the run needs in `grants` up front.

## Getting a capability

There are two ways:

```python
await run.call(search, query="pricing")       # implicit: grants `search` on first use
cap = run.grant(search)                       # explicit: a Capability object
await run.call(cap, query="pricing")
```

Passing a tool to `run.call` (or in `tools=` to `run.agent`) grants it on first use and reuses that capability afterwards. Call `run.grant` yourself when you want to narrow the capability or hand it to a sub-agent. Only the top-level run can grant; sub-runs use the capabilities passed to them.

Each grant is journaled as a `grant_issued` entry.

## Narrowing

`cap.narrow(...)` returns a new, narrower capability. The original is unchanged.

```python
refund = run.grant(issue_refund).narrow(
    max_calls=1,                               # at most one call through this capability
    args={"amount": jl.at_most(200)},          # constraints on argument values
    expires=60,                                # seconds from now
)
```

| Constraint | Allows |
|---|---|
| `jl.at_most(x)`, `jl.at_least(x)` | Numbers up to, or from, `x`. |
| `jl.one_of([...])` | One of the listed values. |
| `jl.equals(v)` | Exactly `v`. |
| `jl.prefix("s")` | Strings starting with `s`. |

Pass a list to combine several constraints on one argument: `args={"amount": [jl.at_least(1), jl.at_most(200)]}`.

**Narrowing only removes permission.** Every ancestor's limits still apply to a narrowed capability, so asking for more has no effect. In the example above, `writes.narrow(args={"path": jl.prefix("/")})` still refused `/etc/passwd`. The same goes for call counts and expiry:

```python
big = run.grant(search).narrow(max_calls=1).narrow(max_calls=5)
await run.call(big, query="1")
await run.call(big, query="2")
# CapabilityError: `search` can't be called: its capability allows 1 call and they've been used

cap = run.grant(search).narrow(expires=0.05)
# ...more than 50 ms later:
# CapabilityError: `search` can't be called: its capability has expired
```

A capability refusal raises `jl.CapabilityError`, a subclass of `jl.Refused`. Like every refusal, it happens before the tool runs, it is journaled, and it replays identically.

## Requiring approval

`cap.requiring_approval()` returns the same capability, but every call through it asks a human first:

```python
cap = run.grant(issue_refund).narrow(args={"amount": jl.at_most(500)})
if run.reveal(order.total) > 100:
    cap = cap.requiring_approval()
await run.call(cap, order_id=order.id, amount=order.total)
```

See [Approvals](approvals.md) and step 5 of the [Tutorial](../getting-started/tutorial.md#step-5-a-human-approves-large-refunds).

## Capabilities and policy

Capabilities and the [policy](labels-and-policy.md) answer different questions, and both are checked on every call, capability first:

- A **capability** says *what* may be called: this tool, with arguments in this range, this many times.
- The **policy** says *on whose say-so*: whether the decision and the arguments came from trusted data.

You usually want both. In the [Tutorial](../getting-started/tutorial.md), the $100 cap limited the damage of an injected refund but didn't stop it; the policy did.

## Sub-agents get only what you hand them

`run.spawn(budget, grants=[...])` starts a sub-run with only the capabilities you pass. It can't grant anything itself:

```python
one = run.grant(search).narrow(args={"query": jl.one_of(["pricing", "refunds"])})
await show("one_of ok", run.call(one, query="pricing"))
await show("one_of bad", run.call(one, query="salaries"))

async with run.spawn(jl.Budget(steps=5), grants=[run.grant(search)]) as child:
    await show("child search", child.call(search, query="x"))
    await show("child write", child.call(write_file, path="/tmp/reports/x", text=""))
```

```text
one_of ok: ok
one_of bad: CapabilityError: `search` can't be called: argument `query` = "salaries" must be one of ["pricing","refunds"]
child search: ok
child write: CapabilityError: a sub-run can't grant `write_file` itself; pass it a capability with spawn(grants=[...])
```

Pass narrowed capabilities to give a sub-agent less than you have. See [Sub-agents](../guides/sub-agents.md).

## MCP tools are pinned

Tools from an MCP server are capabilities too. When granted, the server's description and input schema for that tool are hashed and pinned. If the server later changes the tool's name, description or schema (a "rug pull"), calls are refused with `jl.ManifestChanged` until the tool is granted again. See [MCP](../guides/mcp.md).

## What capabilities don't do

- They check the arguments of the call, not where they came from. An attacker who picks a value inside the allowed range gets through. Use the [policy](labels-and-policy.md) for that.
- They don't scope the credentials your tools use. If `write_file` runs with an account that can write anywhere, a bug in your tool code isn't stopped by a `prefix` constraint on its arguments. Give tools the narrowest credentials you can.
- They only cover calls made through Jackline. See [How Jackline works](overview.md#what-jackline-is-not).

## Related

- [Labels and policy](labels-and-policy.md)
- [Budgets](budgets.md): `steps` limits calls across all tools; `max_calls` limits one capability.
- [Python API reference](../reference/python-api.md)
