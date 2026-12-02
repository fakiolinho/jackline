# Quickstart

In five minutes you will run a small agent under Jackline, give it a hard budget, look at the journal it wrote, replay the run offline, and watch replay catch a code change. You don't need an API key: the model is a scripted mock from `jackline.mock`, which Jackline checks, budgets and records exactly like a real one.

## 1. Install

Install Jackline as described in [Installation](installation.md). You need Python 3.11 or later. Until the first release is tagged, that means building from source, which needs Rust (stable) and [uv](https://docs.astral.sh/uv/):

```bash
git clone https://github.com/fakiolinho/jackline && cd jackline
uv venv --python 3.12 && uv pip install maturin
.venv/bin/maturin develop --uv --release
source .venv/bin/activate
```

Work in a scratch folder of your own for the rest of this page; the commands below assume the virtual environment is active, so `python` and `jackline` come from it.

## 2. Write an agent

Save this as `agent.py`:

```python
import asyncio
import jackline as jl

# A model that answers from a script: no API key, no network.
# price_as makes it cost money as if it were Claude Opus 5.5.
model = jl.mock.model(
    ["Order 1042 was delivered on 28 November."],
    price_as="claude-opus-5-5",
)

@jl.tool(effect="read_only", output=jl.trusted())
def lookup_order(order_id: str) -> dict:
    """Look up an order in our database."""
    return {"id": order_id, "status": "delivered", "date": "2026-11-28"}

async def support_agent(run: jl.Run, order_id: str) -> str:
    order = await run.call(lookup_order, order_id=order_id)
    reply = await run.llm(model, [
        jl.system("Answer the customer in one sentence."),
        jl.user(order),
    ])
    return run.reveal(reply.text)

async def main():
    result = await jl.start(
        support_agent, "1042",
        run_id="quickstart-1",
        journal="runs.db",
        budget=jl.Budget(usd=0.10, steps=10),
    )
    print(result.status)
    print(result.value)
    print(result.spent)

if __name__ == "__main__":
    asyncio.run(main())
```

A few things to notice:

- The agent is an `async` function whose first parameter is the run. Everything that touches the outside world goes through `run`: `run.call` for tools, `run.llm` for models.
- `@jl.tool` declares a tool. `effect="read_only"` says it is safe to repeat. `output=jl.trusted()` says its result comes from your own system. Tools are untrusted unless you say otherwise.
- `run.call` and `run.llm` return **handles**, not plain values. You pass `order` straight into the prompt without reading it. You read a value with `run.reveal(...)`. [Labels and policy](../concepts/labels-and-policy.md) explains why.
- `jl.start` runs the agent with a budget of 10 cents and 10 calls, and records everything in `runs.db`.

Run it:

```bash
python agent.py
```

```text
completed
Order 1042 was delivered on 28 November.
{'usd': 0.000384, 'input_tokens': 41, 'output_tokens': 11, 'steps': 2}
```

The mock doesn't report real token usage, so it estimates it from the size of the prompt and reply. Two steps were used: one tool call and one model call.

!!! note "Run IDs are unique"
    Running `agent.py` a second time raises `jl.RunExists`, because `quickstart-1` is already in `runs.db`. Delete `runs.db` or pick another `run_id`. If you leave `run_id` out, Jackline generates one.

## 3. Look at the journal

Every call was written to the journal before it ran, and its result after. The `jackline` command shows it:

```bash
jackline --journal runs.db show quickstart-1
```

```text
   0  run_started         started (steps=10, usd_micros=100000; code —)
   1  grant_issued        capability 0 for lookup_order
   2  intent              root#0       tool  lookup_order({"order_id": "1042"})  reserved $0.0000
   3  result              effect 0     → {"date": "2026-11-28", "id": "1042", "status": "d…  cost $0.0000
   4  intent              root#1       llm   mock:mock({"messages": [{"content": "Answer the customer in…)  reserved $0.0227
   5  result              effect 1     → {"content": [{"text": "Order 1042 was delivered o…  cost $0.0004
   6  reveal              host read a value → context now includes [trusted, from lookup_order@root#0, mock:mock@root#1]
   7  run_ended           ended: completed, spent $0.0004
```

Look at entry 4. Before the model call ran, Jackline reserved $0.0227, the most that call could possibly cost. It actually cost $0.0004. A call is only allowed if its worst case fits in what's left of the budget. That is how the budget is a hard limit rather than an alert. See [Budgets](../concepts/budgets.md).

`root#1` is the call's identity: the second call made by the main task. You can ask why any call was allowed:

```bash
jackline --journal runs.db explain quickstart-1 'root#1'
```

```text
#4 intent
  llm mock:mock  class=read_only  key=330f513e659168c83a86b36c5cab9d19
  args: {"messages": [{"content": "Answer the customer in one sentence.", "role": "system"}, {"content": {"date": "2026-11-28", "id": "1042", "status": "delivered"}, "role": "user"}]}
  decided in context: trusted, from the host
  reserved: $0.0227, 449 in / 1024 out tokens
#5 result
  outcome: {"status": "ok", "value": {"content": [{"text": "Order 1042 was delivered on 28 November.", "type": "text"}], "model": "claude-opus-5-5", "raw": null, "stop_reason": "end_turn", "text": "Order 1042 w…
  label: trusted, from lookup_order@root#0, mock:mock@root#1
  cost: $0.0004
```

## 4. Replay it offline

Save this as `replay.py`:

```python
import asyncio
import jackline as jl
from agent import support_agent

async def main():
    again = await jl.replay(support_agent, "quickstart-1", journal="runs.db")
    print(again.status, "|", again.value)

asyncio.run(main())
```

```bash
python replay.py
```

```text
completed | Order 1042 was delivered on 28 November.
```

Replay ran your agent function again, but every tool call and model call returned its recorded result. Nothing was executed and nothing left the process. The CLI does the same, and exits with a non-zero code if the replay fails, which makes it usable in CI:

```bash
jackline --journal runs.db replay agent:support_agent quickstart-1
```

```text
✅ quickstart-1 replayed offline (completed), no model or tool calls
```

## 5. Watch replay catch a change

Now change the system prompt in `agent.py` from `"Answer the customer in one sentence."` to `"Answer the customer in two sentences."` and replay again:

```bash
python replay.py
```

```text
Traceback (most recent call last):
  ...
_jackline.Divergence: replay diverged at root#1: `mock:mock` was called with different arguments
  recorded: {"messages":[{"content":"Answer the customer in one sentence.","role":"system"},{"content":{"date":"2026-11-28","id":"1042","status":"delivered"},"role":"user"}]}
  this run: {"messages":[{"content":"Answer the customer in two sentences.","role":"system"},{"content":{"date":"2026-11-28","id":"1042","status":"delivered"},"role":"user"}]}
```

Replay doesn't quietly call the model again. It stops at the first call that doesn't match the recording, names it, and shows both versions. A recorded run is a regression test you got for free. Change the prompt back before you continue.

## 6. Hit the budget

Give the same agent less money than its model call could cost. Save this as `budget.py`:

```python
import asyncio
import jackline as jl
from agent import support_agent

async def main():
    result = await jl.start(
        support_agent, "1042",
        journal="runs.db",
        budget=jl.Budget(usd=0.01),
    )
    print(result.status)
    print(type(result.error).__name__)
    print(result.error)
    print(result.spent)

asyncio.run(main())
```

```text
failed
BudgetExceeded
budget exceeded (money): `mock:mock` needs up to $0.022725 in the worst case, only $0.010000 left
{'usd': 0.0, 'input_tokens': 0, 'output_tokens': 0, 'steps': 1}
```

The model call was refused before it was sent, so it cost nothing. Only the tool call ran. `jl.start` doesn't raise when the agent fails: it returns a result with `status="failed"` and the exception in `result.error`. The refusal is in the journal too, and a replay refuses at the same point in the same way.

## What you've seen

- Every call goes through `run`, and Jackline checks, budgets and records it.
- The journal is written ahead of each call, and you can read it with `jackline show` and `jackline explain`.
- Replay makes zero external calls and fails loudly on any change.
- A budget refuses a call whose worst case doesn't fit, before anything is spent.

## Next steps

- [Tutorial](tutorial.md): build a refund agent step by step, with capabilities, a policy that stops a prompt injection, and a human approval.
- [How Jackline works](../concepts/overview.md): the model behind all of this.
- [Using Claude](../guides/anthropic.md): swap the mock for a real model.
