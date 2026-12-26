# Budgets

A Jackline budget is a hard limit, not an alert. Before every model or tool call, the kernel reserves the most that call could cost, and refuses the call if that doesn't fit in what's left. This page shows a runaway loop being stopped, explains how the worst case is computed, covers every budget dimension and sub-agent budgets, and states the conditions the guarantee depends on.

## A runaway loop, stopped

This agent never decides it's done. Every reply uses its full 4,000 output tokens, priced as Claude Opus 5.5:

```python
import asyncio
import jackline as jl

# Every reply uses its full 4,000 output tokens, like a model stuck in a loop.
stuck = {"text": "Let me check that again.", "usage": {"input_tokens": 30, "output_tokens": 4_000}}
model = jl.mock.model([stuck] * 1_000, price_as="claude-opus-5-5", max_tokens=4_000)

async def runaway(run: jl.Run) -> dict:
    calls = 0
    try:
        while True:  # never decides it's done
            await run.llm(model, [jl.user("Find the cheapest flight to Lisbon.")])
            calls += 1
    except jl.BudgetExceeded as stop:
        return {"calls": calls, "stopped": stop.message, "remaining": run.remaining["usd"]}

async def main():
    result = await jl.start(runaway, run_id="runaway", journal="budgets.db",
                            budget=jl.Budget(usd=0.50))
    print(result.value)
    print(result.spent)

asyncio.run(main())
```

```text
{'calls': 6, 'stopped': 'budget exceeded (money): `mock:mock` needs up to $0.081700 in the worst case, only $0.019280 left', 'remaining': 0.01928}
{'usd': 0.48072, 'input_tokens': 180, 'output_tokens': 24000, 'steps': 6}
```

The seventh call was refused while there was still $0.019 left, because the call *could* have cost $0.0817. Nothing was sent. The run spent $0.48 of its $0.50 and could never have gone over.

The journal shows the reservation next to the actual cost of each call:

```bash
jackline --journal budgets.db explain runaway 'root#0'
```

```text
#1 intent
  llm mock:mock  class=read_only  key=7fe858d882017cd3e3c320aba93bd2d2
  args: {"messages": [{"content": "Find the cheapest flight to Lisbon.", "role": "user"}]}
  decided in context: trusted, from the host
  reserved: $0.0817, 340 in / 4000 out tokens
#2 result
  outcome: {"status": "ok", "value": {"content": [{"text": "Let me check that again.", "type": "text"}], "model": "claude-opus-5-5", "raw": null, "stop_reason": "end_turn", "text": "Let me check that again.", "…
  label: trusted, from mock:mock@root#0
  cost: $0.0801
```

The refusal itself is journaled, and a [replay](journal-and-replay.md) refuses at the same call in the same way.

## How the worst case is computed

For a model call, the reservation is:

- **Input tokens:** a safe overestimate of one token per byte of the prompt's JSON, plus overhead for message framing. Real tokens are several bytes each, so this over-reserves. The Anthropic adapter can use the provider's token-counting endpoint instead, for a tighter bound at the cost of one extra request per call (`jl.models.anthropic(client, count_tokens=True)`). See [Using Claude](../guides/anthropic.md).
- **Output tokens:** the request's `max_tokens`, in full.
- **Money:** input priced at the most expensive rate it could be billed (the cache-write rate), output at the output rate. When server-side refusal fallbacks are on, rates are raised to a ceiling that covers any fallback model, because the API chooses which model answers.

After the call, the reservation is replaced by the actual cost from the provider's reported usage, and the difference goes back into the budget. An answer from a fallback model is priced at the model that actually answered.

For a tool call, the reservation is the tool's declared `cost` (in dollars per call) plus one step.

Money is computed in Rust from a versioned price table of Claude models. For any other model, pass prices in dollars per million tokens:

```python
model = jl.mock.model(["hi"], price_as="my-local-model")
# With budget=jl.Budget(usd=1.00) and no price for the model:
#   NoPrice: no price is known for model `my-local-model`, so a money budget can't be enforced; add it with prices={...}

result = await jl.start(agent, journal=jl.journal.memory(), budget=jl.Budget(usd=1.00),
                        prices={"my-local-model": {"input": 1.0, "output": 4.0}})
print(result.status, result.spent)
```

```text
completed {'usd': 1.3e-05, 'input_tokens': 9, 'output_tokens': 1, 'steps': 1}
```

Without a money budget, a model with no price is fine: it simply costs nothing.

## Budget dimensions

Every field of `jl.Budget` is optional, and you can combine any of them. A call must fit in all of them at once.

| Field | Limits |
|---|---|
| `usd` | Money, in dollars, across model calls and tool costs. |
| `input_tokens`, `output_tokens` | Totals across all model calls. |
| `steps` | Number of model and tool calls. |
| `minutes`, `seconds` | A wall-clock deadline from the start of the run. |
| `context_tokens` | The most input any single model call may have. |
| `max_tool_result_tokens` | Tool results larger than this can't be put into a model's context. |
| `approvals` | How many times the run may ask a human. See [Approvals](approvals.md). |
| `approval_ttl` | How long an approval request stays valid, in seconds (default 24 hours). |

Each limit raises its own subclass of `jl.Refused` when it is hit:

```python
# A tool still running when the deadline passes is cut off. Budget(seconds=1):
DeadlineExceeded: `slow_report` was still running at the run's deadline

# One model call with a 50,000-character prompt. Budget(context_tokens=20_000):
ContextTooLarge: this call's input may reach 50305 tokens, above the per-call limit of 20000

# A 120 KB tool result passed into a prompt. Budget(max_tool_result_tokens=10_000):
OversizedInput: a tool result (value 0) is larger than max_tool_result_tokens (10000) and can't go into model context; trim it first
```

`DeadlineExceeded` and `ContextTooLarge` are subclasses of `jl.BudgetExceeded`, so `except jl.BudgetExceeded` catches them. `NoPrice` and `OversizedInput` are not; catch `jl.Refused` to handle every kind of refusal. The [errors reference](../reference/errors.md) has the full hierarchy.

The oversized-result limit is a defense against tools (or attackers) that return huge outputs to inflate the cost of every later model call. The result is still stored; it just can't go into a prompt until you trim it.

## Seeing what's left

```python
run.remaining   # {'usd': 0.299828, 'input_tokens': None, 'output_tokens': None, 'steps': None, 'seconds': None}
run.spent       # what this run or sub-run has spent so far
result.spent    # the total, after jl.start returns
```

`None` means unlimited. You can show `run.remaining` to the model, so it can plan within its budget. `run.remaining` is recorded like everything else, so it replays identically.

## Tool costs

If a tool calls a paid API, declare what each call costs:

```python
@jl.tool(effect="read_only", cost=0.02)
def paid_search(query: str) -> list:
    """A search API that costs 2 cents per call."""
    return [f"result for {query}"]
```

The cost is reserved and charged like a model call. Jackline can't see costs you don't declare: a tool that charges money with `cost=0` is outside the budget.

## Sub-agent budgets

`run.spawn` carves a slice out of the parent's budget for a sub-agent. The slice is reserved from the parent when the sub-run starts, the sub-run can never spend more than it, and whatever it doesn't use goes back to the parent when it ends:

```python
async def subrun(run: jl.Run):
    async with run.spawn(jl.Budget(usd=0.05), grants=[run.grant(paid_search)]) as research:
        n = 0
        try:
            while True:
                await research.call(paid_search, query=f"q{n}")
                n += 1
        except jl.BudgetExceeded as e:
            print("sub-run stopped:", e)
        print("sub-run spent:", research.spent)
    print("parent remaining after the sub-run:", run.remaining["usd"])

await jl.start(subrun, journal=jl.journal.memory(), budget=jl.Budget(usd=1.00))
```

```text
sub-run stopped: budget exceeded (money): `paid_search` needs up to $0.020000 in the worst case, only $0.010000 left in sub-run account 1
sub-run spent: {'usd': 0.04, 'input_tokens': 0, 'output_tokens': 0, 'steps': 2}
parent remaining after the sub-run: 0.96
```

A sub-run bigger than what the parent has left is refused when you spawn it. The run's deadline applies to all its sub-runs. Sub-runs also get only the capabilities you pass in `grants`; see [Capabilities](capabilities.md) and [Sub-agents](../guides/sub-agents.md).

## Budgets survive pauses and crashes

Budget state is in the journal. A [resumed](resume.md) run continues with exactly what it had left; resuming never refills a budget. While a run waits for a human approval, the waiting call's reservation stays held, and the wait counts against any deadline.

## The conditions

The promise is: **a run never starts a call whose worst-case cost doesn't fit, so for tokens and money, actual spend can't exceed the budget.** It depends on:

- **The price table being right.** Its version is recorded in each run's journal.
- **The provider honouring `max_tokens`.** Output can't exceed what was reserved unless the provider ignores it.
- **An upper bound on input tokens before the call.** Jackline uses the byte-count overestimate or the provider's counting endpoint, never an average.
- **Tools declaring their costs.**
- **Deadlines being enforced from Python.** A call still running at the deadline is cancelled with `asyncio.timeout`. Overshoot is bounded by how quickly the cancellation takes effect. Synchronous tools (plain `def` that block, such as `time.sleep` or a blocking HTTP call) run in a daemon worker thread so the event loop and deadline are not blocked: the run stops waiting and records `DeadlineExceeded`, and calls after the deadline are refused. Python cannot kill a thread, so a late synchronous tool may finish in the background; under `jl.strict()` it loses mediation when the effect ends, so late network/subprocess calls are refused. Write slow tools as `async def` when you need cooperative cancellation.

If a provider ever bills more than was reserved, the actual cost is charged, the result entry is flagged `overshoot`, and `jackline show` marks it. It is never hidden. You can check a journal for it:

```python
over = [e for e in jl.journal.entries("runaway", journal="budgets.db")
        if e["kind"] == "result" and e["overshoot"]]
```

## Related

- [Capabilities](capabilities.md): limit how many times a specific tool can be called.
- [Sub-agents](../guides/sub-agents.md)
- [Python API reference](../reference/python-api.md)
