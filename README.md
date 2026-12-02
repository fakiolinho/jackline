# Jackline

A safety line for AI agents. A jackline is the line along a ship's deck that crew clip into, so they can move anywhere without going overboard. Jackline does the same for agents: an embeddable Rust kernel, used from Python first and TypeScript later, that sits between an agent and the outside world.

Every LLM call, tool call, approval and sub-agent that goes through Jackline is:

- **budgeted:** worst-case cost is reserved before each call, so a run can never overspend;
- **permission-checked:** tools can only be used through permissions the agent was given, and permissions can only be narrowed;
- **policy-checked on data flow:** untrusted or secret data can't reach the tools the policy forbids;
- **journaled:** recorded before and after it runs, so runs can be resumed safely, audited and replayed as tests.

> **Status: early prototype, milestone M3 of 5.** Recording, offline replay, hard budgets, capabilities and data-flow policy work. Human approvals and crash-safe resume are designed but not built yet. Not for production use.

## What works today

### Recording and replay (M1)

- **Every effect is journaled before it runs.** LLM calls, tool calls, clock reads and random numbers go through the Rust kernel. Each intent is written durably to a hash-chained SQLite journal before the call is allowed.
- **Any recorded run replays offline** with zero model or tool calls, and returns the same result.
- **Changes are caught.** If the agent's code makes a different call, skips one or returns something else, replay raises `Divergence` naming the exact call and showing both versions.
- **Parallel calls replay correctly** in any completion order (`run.gather`).
- **Edited journals are detected** through the hash chain.
- **An Anthropic adapter** uses your own `anthropic` client, with server-side refusal fallbacks on by default.

```python
import jackline as jl

@jl.tool(effect="read_only")
async def lookup_order(order_id: str) -> dict: ...

async def agent(run: jl.Run, order_id: str):
    order = await run.call(lookup_order, order_id=order_id)
    reply = await run.llm(model, [jl.user(order)])
    return run.reveal(reply.text)

result = await jl.start(agent, "1042", run_id="t-77", journal="runs.db")
again  = await jl.replay(agent, "t-77", journal="runs.db")   # no network, same result
```

### Hard budgets (M2)

- **A run can never overspend.** Before every LLM or tool call, the kernel reserves its worst-case cost: input tokens priced at the most expensive rate they could be billed, plus `max_tokens` of output. If that doesn't fit what's left, the call is refused before anything is sent.
- **Several dimensions at once:** money, input tokens, output tokens, number of calls, and a wall-clock deadline that also cuts off calls still running.
- **Sub-agents get a slice.** `run.spawn(jl.Budget(usd=0.25))` carves a budget out of the parent; the sub-agent can't exceed it, and whatever it doesn't use returns.
- **Oversized tool results stay out of prompts,** and a per-call input limit stops runaway context growth.
- **Money is computed in Rust** from a versioned price table of Claude models, with `prices=` for other models. Answers from a server-side fallback are priced at the model that actually answered.
- **Refusals are journaled and replay identically,** and `run.remaining` shows the model what's left.
- **The guarantee has conditions** (spec G2): the price table must be right, the provider must honour `max_tokens`, and tools must declare what they cost. If a provider ever bills more than the reservation, the overspend is charged, flagged in the journal and reported, never hidden.

```python
result = await jl.start(agent, budget=jl.Budget(usd=2.00, minutes=5, steps=50))
result.spent   # {"usd": 1.90, "input_tokens": 25200, "output_tokens": 84000, "steps": 27}
```

### Capabilities and data-flow policy (M3)

- **Tools are called through capabilities** that can only be narrowed: `run.grant(issue_refund).narrow(max_calls=1, args={"amount": jl.at_most(200)})`. Sub-agents get only the capabilities passed to them. `jl.start(grants=[...])` limits which tools a run may use at all.
- **Every value carries a label:** trusted or untrusted, who may read it, tags such as `secret:payroll`, and where it came from. Tools declare their output's label; model output inherits the labels of everything the model read; a tool called with untrusted arguments returns untrusted data.
- **Reading a value has consequences.** `run.reveal(handle)` raises the run's context label, so if your code branches on untrusted text, every later call carries that label. Passing a handle along without reading it keeps the context clean.
- **A declarative policy is checked on every tool call:** `jl.requires_trusted(...)`, `jl.no_flow(...)`, `jl.approve_if_untrusted(...)`. Refusals explain which rule fired and trace the data back to its source. Policies export to a file for review.
- **Checked endorsements:** `run.endorse(value, check=order_belongs_to, ...)` makes a value trusted only if a trusted verifier says so, and only that exact value.
- **MCP tools are pinned when granted.** If a server later changes a tool's description or schema (a "rug pull"), calls are refused until it's granted again.
- **Typed model output** with `run.llm(..., output=PydanticModel)`, using the provider's structured outputs.

Run `python examples/m3_injection_demo.py` to watch a fully compromised model try four injection attacks on a refund agent. One genuine refund goes through; the other three are refused.

**Honest limits:** Jackline is a library, so it can't stop your own code from calling an API directly (spec N1). Strict labels refuse some legitimate work: research on a similar design solved about half the tasks an undefended agent did (spec G4). Policy rules that ask for a human (`otherwise="approve"`) refuse until approvals arrive in M4. The MCP adapter has been tested against a fake session only.

Demos: `python examples/m1_replay_demo.py`, `python examples/m2_budget_demo.py` and `python examples/m3_injection_demo.py` (no API key needed).

### Developing

Requires Rust (stable) and [uv](https://docs.astral.sh/uv/).

```bash
uv venv --python 3.12 && uv pip install maturin pytest pytest-asyncio pydantic anthropic
```

```bash
.venv/bin/maturin develop --uv && .venv/bin/pytest && cargo test --workspace --exclude jackline-py
```

| Path | Contents |
|---|---|
| `crates/jackline-core` | Canonical encoding, journal entries and hash chain, price table, the run state machine |
| `crates/jackline-budget` | The budget ledger (property-tested) |
| `crates/jackline-policy` | Labels, policy rules and capability constraints |
| `crates/jackline-journal` | SQLite journal store |
| `crates/jackline-py` | Python binding (PyO3) |
| `python/jackline` | The Python package |
| `tests/`, `examples/` | Python tests and demos |

## What's here

| Path | What it is |
|---|---|
| [`docs/spec/guarantees.md`](docs/spec/guarantees.md) | The guarantee specification: what Jackline promises, what it doesn't, and how each promise will be tested. |
| [`docs/spec/python-api.md`](docs/spec/python-api.md) | Draft of the Python API: runs, handles and labels, tools and capabilities, policies, approvals, budgets, resume and replay, with a full example. |
| [`docs/spec/kernel-architecture.md`](docs/spec/kernel-architecture.md) | Draft of the Rust kernel architecture: the effect protocol, call identity, labels, budget ledger, policy engine, journal, bindings, performance targets and the build order for the prototype. |
| [`docs/competitors.md`](docs/competitors.md) | Jackline against its closest competitors (Nudge, BAML, Chidori, ETAS, CaMeL), promise by promise, from reading their source code and papers. |
| [`reports/Kedge language due diligence.md`](<reports/Kedge language due diligence.md>) | Due-diligence report: competitors, demand, feasibility, name check, adoption lessons and research papers. Explains why Jackline is a library first rather than a new language. Written under the earlier working name, "Kedge". |
| [`research_notes/`](research_notes) | The underlying research notes, with sources. |

## Decisions so far

- **Library first.** Developers keep writing agents in Python; a Jackline language comes later only if the library is adopted.
- **Conservative data-flow labels first,** designed so a CaMeL-style planner/quarantine split can be added later.
- **Local SQLite journal first, then Temporal** as the first durable backend.
- **Policy written in Python first,** exportable to a reviewable policy file later.
- **Strict by default,** with a clear explanation for every refusal.
- **Name: Jackline,** replacing the working name "Kedge", which other AI agent projects already use.
- **MIT licence.**

## Open questions

- Target customers and business model.
- How Jackline relates to BAML and Nudge.

## Licence

[MIT](LICENSE)
