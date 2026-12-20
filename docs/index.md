# Jackline

**A safety line for AI agents.** A jackline is the line along a ship's deck that crew clip into, so they can move anywhere without going overboard. Jackline does the same for agents. It's a small Rust kernel, used from Python, that sits between your agent and the outside world, and makes every model call and tool call:

<div class="grid cards" markdown>

-   :material-cash-lock: **Budgeted**

    ---

    Each call's worst-case cost is reserved before it runs, so a run can never overspend: money, tokens, steps and wall-clock time.

    [:octicons-arrow-right-24: Budgets](concepts/budgets.md)

-   :material-key-chain: **Permission-checked**

    ---

    Tools are called through capabilities that can only be narrowed, such as "refunds up to $200, once".

    [:octicons-arrow-right-24: Capabilities](concepts/capabilities.md)

-   :material-shield-lock: **Policy-checked on data flow**

    ---

    Every value carries a label. Text from an attacker's email can't trigger a payment, and secrets can't reach an outbound tool.

    [:octicons-arrow-right-24: Policies](policies/index.md)

-   :material-book-lock: **Journaled**

    ---

    Written down before and after it runs, in a tamper-evident journal. Runs resume safely after a crash, and replay offline as tests.

    [:octicons-arrow-right-24: Journal and replay](concepts/journal-and-replay.md)

</div>

## What it looks like

```python
import jackline as jl

@jl.tool(effect="irreversible")
async def issue_refund(order_id: str, amount: float) -> dict: ...

async def agent(run: jl.Run, order_id: str):
    refund = run.grant(issue_refund).narrow(max_calls=1, args={"amount": jl.at_most(200)})
    ...

result = await jl.start(
    agent, "1042",
    budget=jl.Budget(usd=2.00, minutes=5),
    policy=jl.Policy([jl.requires_trusted("issue_refund", otherwise="approve")]),
    journal="runs.db",
)
```

The agent is ordinary Python. Jackline doesn't replace your framework or your model client. It's the layer underneath that makes the promises hold.

## Why it exists

Agents read untrusted text: emails, web pages, tool output. Then they act: send money, send messages, change records. Prompt-injection defences inside the model reduce the risk but can't rule it out. Jackline enforces the limits *outside* the model, in code that an injected instruction can't talk its way past.

On the AgentDojo prompt-injection benchmark, we gave Jackline a scripted model that obeys every injected instruction. **None of the 935 attacks that try an action got through**, against 64.1% with no defence. Strict rules have a cost: with Claude Haiku 5.5, 35% of legitimate tasks complete under Jackline, against 90% without it. The [benchmarks page](benchmarks.md) shows every number and how it was measured.

## Where to start

- **New here?** Read the [Quickstart](getting-started/quickstart.md) (5 minutes, no API key), then the [Tutorial](getting-started/tutorial.md).
- **Want the mental model?** Read [How Jackline works](concepts/overview.md).
- **Writing rules?** Read [Policies](policies/index.md), then choose between [library rules](policies/index.md#library-declarative-rules-in-code) and [gateway TOML](policies/index.md#gateway-one-native-toml-model).
- **Have a specific job to do?** See the [Guides](guides/anthropic.md).
- **Evaluating it for production?** Read the [Security model](security-model.md), including what Jackline *doesn't* promise.
- **Using a coding agent?** Point it at [`llms.txt`](https://fakiolinho.github.io/jackline/llms.txt) and see [Coding agents](guides/coding-agents.md).

!!! warning "Early software"
    Jackline is pre-1.0 (0.4). The kernel, budgets, policy, approvals, resume and CLI work and are tested. It has run against a real model API only in benchmarks, and the API may still change. Don't rely on it in production yet.
