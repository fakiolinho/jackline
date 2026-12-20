# Use Claude through the Anthropic adapter

**What you'll do:** call Claude from a Jackline run with your own `anthropic` client, pick a model, decide whether to use server-side fallbacks, get typed output with Pydantic, tighten budget reservations with token counting, and price models Jackline doesn't know.

**Prerequisites:**

- Jackline installed ([Installation](../getting-started/installation.md)) and the [Quickstart](../getting-started/quickstart.md) done.
- The `anthropic` package (`pip install anthropic`) and, for live calls, an `ANTHROPIC_API_KEY`.
- `pydantic` for typed output.

!!! note "How this page was checked"
    Every snippet was run against a fake client with the same shape as `anthropic.AsyncAnthropic` (step 7 shows it). The request shapes and costs below are what the adapter really produced. No request went to the Anthropic API, and the adapter has not yet been tested against the live API.

## 1. Create the adapter with your own client

The adapter wraps the official SDK. You build the client, so API keys, retries, timeouts and proxies stay under your control.

```python
import anthropic
import jackline as jl

client = anthropic.AsyncAnthropic(max_retries=3, timeout=60.0)
claude = jl.models.anthropic(client, model="claude-sonnet-5-5", max_tokens=4_000)
```

`jl.models.anthropic(client, model, **kwargs)` is shorthand for `jl.models.Anthropic(client, model, ...)`. The options are:

| Option | Default | What it does |
|---|---|---|
| `model` | `"claude-opus-5-5"` | The model ID sent to the API. Also the key in the price table. |
| `max_tokens` | `16_000` | Output limit per call. The budget reserves all of it, so keep it as low as the task allows. |
| `fallbacks` | `"default"` | Server-side refusal fallbacks (step 3). Ignored for models that don't support them. |
| `count_tokens` | `False` | Count input tokens exactly before each call (step 5). |

Constructing the client needs no key. A key is only needed when a request is actually sent. That matters for replay, which never sends one (see [Testing with replay](testing-with-replay.md)).

## 2. Make calls

Pass the adapter to `run.llm`. Leading `jl.system(...)` messages become the API's top-level `system` parameter.

```python
async def summarise(run: jl.Run, text: str) -> str:
    reply = await run.llm(claude, [jl.system("Be brief."), jl.user(text)])
    return run.reveal(reply.text)

result = await jl.start(summarise, "Hi", budget=jl.Budget(usd=1.00))
```

With `model="claude-opus-5-5"` and fallbacks on, the client received exactly this:

```python
client.beta.messages.create(
    model="claude-opus-5-5",
    max_tokens=16000,
    messages=[{"role": "user", "content": "Hi"}],
    system="Be brief.",
    betas=["server-side-fallback-2026-07-01"],
    fallbacks="default",
)
```

The handle points at a dict with `text`, `stop_reason`, `model` (the model that answered), `usage`, `content` (the raw blocks, thinking blocks included), `tool_calls` and `raw` (the full response).

Any other keyword you give `run.llm` goes into the request unchanged, so per-call settings work:

```python
reply = await run.llm(claude, [jl.user("Hi")], max_tokens=256, temperature=0.2)
```

That call sent `max_tokens=256` and `temperature=0.2`. Options are part of the recorded request, so changing them later makes replay report a `Divergence`.

## 3. Choose whether to use server-side fallbacks

With `fallbacks="default"`, if the model declines a request, the API retries it on a fallback model inside the same call. The adapter turns this on for the models that accept it: `claude-fable-5-2`, `claude-fable-5-1`, `claude-opus-5-5`, `claude-opus-5` and `claude-sonnet-5-5`. For every other model it is switched off silently.

Turn it off explicitly with `fallbacks=None`:

```python
claude = jl.models.anthropic(client, model="claude-opus-5-5", fallbacks=None)
```

Two things change when fallbacks are on:

- **The reservation is larger.** The kernel can't know which model will answer, so it reserves at the most expensive rate a fallback might use ($6.25 per million input tokens at the cache-write rate, $25 per million output). One call to `claude-opus-5-5` with the default `max_tokens=16_000` reserved $0.4019 with fallbacks on, and $0.3215 with them off. With `max_tokens=1_000` the same call reserved $0.0269 and $0.0215.
- **The answer is priced at the model that served it.** The adapter reads the `model` field of the response. A reply served by `claude-opus-4-8` for 1,200 input and 300 output tokens cost $0.0135, not the $0.0108 Opus 5.5 would have cost.

If the model still declines (`stop_reason == "refusal"`), the adapter raises `jackline.models.ModelRefused`. Your agent sees it as `jl.EffectFailed` with `error_type == "ModelRefused"`:

```python
async def ask(run: jl.Run) -> list:
    try:
        await run.llm(claude, [jl.user("Hi")])
    except jl.EffectFailed as exc:
        return [exc.error_type, str(exc)]
```

```text
['ModelRefused', 'ModelRefused at root#0: claude-haiku-5-5 declined the request']
```

The failure is journaled, and replay raises the same error at the same point.

## 4. Get typed output with Pydantic

Pass `output=` a Pydantic model. The adapter asks the API for structured output with a JSON schema, and Jackline validates the reply.

```python
from typing import Literal
from pydantic import BaseModel

class Triage(BaseModel):
    category: Literal["refund", "bug", "question"]
    order_id: str | None

async def triage_ticket(run: jl.Run, ticket: str) -> dict:
    triage = await run.llm(claude, [jl.user(ticket)], output=Triage)
    return run.reveal(triage)
```

With the reply `{"category": "refund", "order_id": "1042"}` the run returned `{'category': 'refund', 'order_id': '1042'}`. The request carried:

```python
output_config={"format": {"type": "json_schema", "schema": {
    "properties": {
        "category": {"enum": ["refund", "bug", "question"], "title": "Category", "type": "string"},
        "order_id": {"anyOf": [{"type": "string"}, {"type": "null"}], "title": "Order Id"},
    },
    "required": ["category", "order_id"],
    "title": "Triage",
    "type": "object",
    "additionalProperties": False,
}}}
```

Jackline adds `"additionalProperties": false` to every object in the schema.

The handle points at the validated object, so you can take fields without revealing the rest: `triage.order_id` is a handle with its own label. Pass it into tool arguments as it is.

If the reply doesn't validate, the call fails with `jl.EffectFailed` and `error_type == "ValidationError"`. A reply of `{"category": "complaint", ...}` gave:

```text
ValidationError at root#0: 1 validation error for Triage
category
  Input should be 'refund', 'bug' or 'question' [type=literal_error, input_value='complaint', input_type=str]
```

Typed output is still model output. Its label is the combined label of everything the model read, so a triage of an untrusted ticket is untrusted. See [Labels and policy](../concepts/labels-and-policy.md).

## 5. Tighten reservations with token counting

Before each call, the kernel reserves the worst case. By default the adapter bounds input at one token per byte of the request JSON, which is safe but generous. With `count_tokens=True`, the adapter asks the API's token-counting endpoint first:

```python
claude = jl.models.anthropic(client, model="claude-opus-5-5", fallbacks=None, count_tokens=True)
```

For the same short prompt, the reserved input dropped from 316 tokens (the byte bound) to the 25 tokens the endpoint reported. With fallbacks on, the counted number gets a 35% margin, because a fallback model may tokenize differently.

The trade-off:

- It is one extra API request per model call, sent before the reservation. That request is not itself recorded in the journal.
- It only tightens the input side. Output is always reserved at `max_tokens`, which is usually the larger part. Lowering `max_tokens` saves more.
- Replay never calls it, because replay doesn't reserve anything.

## 6. Price models and set your own prices

Money budgets are computed in the kernel from a versioned price table (`anthropic-2026-11-03`, recorded in every run's `run_started` entry). Prices are dollars per million tokens:

| Model | Input | Output | Cache write | Cache read |
|---|---|---|---|---|
| `claude-fable-5-2`, `claude-mythos-5-2` | $8 | $40 | $10 | $0.20 |
| `claude-fable-5-1`, `claude-mythos-5-1`, `claude-fable-5` | $10 | $50 | $12.50 | $1 |
| `claude-opus-5-5` | $4 | $20 | $5 | $0.20 |
| `claude-opus-5`, `claude-opus-4-8`, `claude-opus-4-7`, `claude-opus-4-6` | $5 | $25 | $6.25 | $0.50 |
| `claude-sonnet-5-5` | $2 | $10 | $2.50 | $0.10 |
| `claude-sonnet-5` | $2 | $10 | $2.50 | $0.20 |
| `claude-sonnet-4-6` | $3 | $15 | $3.75 | $0.30 |
| `claude-haiku-5-5` | $0.10 | $0.50 | $0.125 | $0.01 |
| `claude-haiku-4-5` | $1 | $5 | $1.25 | $0.10 |

`claude-haiku-5-5` has a long-context rate: above 100,000 input tokens, the whole request is billed at $0.50 input and $2.50 output. A call with 150,000 input and 10,000 output tokens cost $0.10; one with 50,000 and 10,000 cost $0.01.

The table is a copy of list prices on its version date. Check it against Anthropic's pricing page before relying on it for billing.

For a model not in the table, a run with a money budget refuses the call before sending it:

```text
NoPrice: no price is known for model `claude-custom-1`, so a money budget can't be enforced; add it with prices={...}
```

Add or override prices per run with `prices=`:

```python
result = await jl.start(
    summarise, "Hi",
    budget=jl.Budget(usd=1.00),
    prices={"claude-custom-1": {"input": 1.0, "output": 4.0}},
)
```

`input` and `output` are required. `cache_write` and `cache_write_1h` are optional and default to 1.25 times and 2 times the input price; `cache_read` defaults to 0.1 times input. Overrides are recorded in the journal with the run. The key is the adapter's `model` string.

Without a money budget, no price is needed and `result.spent["usd"]` is `0.0` for unpriced models. Token and step counts are still tracked.

## 7. Test without the network

Any object with the same `messages.create`, `beta.messages.create` and (for `count_tokens=True`) `messages.count_tokens` coroutines works as the client. This is the fake used to check this page:

??? example "A fake `AsyncAnthropic` for tests"

    ```python
    from types import SimpleNamespace

    class Block(SimpleNamespace):
        def model_dump(self, mode="json", exclude_none=False):
            return {k: v for k, v in vars(self).items() if not (exclude_none and v is None)}

    class FakeMessages:
        def __init__(self, text="Hello there", served=None):
            self.calls, self.counted, self.text, self.served = [], [], text, served

        async def create(self, **kwargs):
            self.calls.append(kwargs)
            usage = {"input_tokens": 1200, "output_tokens": 300}
            return SimpleNamespace(
                content=[Block(type="text", text=self.text)], stop_reason="end_turn",
                model=self.served or kwargs["model"],
                model_dump=lambda mode="json": {"usage": usage},
            )

        async def count_tokens(self, **kwargs):
            self.counted.append(kwargs)
            return SimpleNamespace(input_tokens=25)

    class FakeAsyncAnthropic:
        """Same .messages and .beta.messages shape as anthropic.AsyncAnthropic()."""
        def __init__(self, text="Hello there", served=None):
            self.messages = FakeMessages(text)
            self.beta = SimpleNamespace(messages=FakeMessages(text, served))
    ```

With it, the call in step 2 completed with `Hello there` and spent `{'usd': 0.0108, 'input_tokens': 1200, 'output_tokens': 300, 'steps': 1}`: 1,200 tokens at $4 plus 300 at $20 per million. Calls with fallbacks on land in `client.beta.messages.calls`; calls without them in `client.messages.calls`.

For most tests you don't need a fake client at all. `jl.mock.model([...], price_as="claude-opus-5-5")` is a scripted model that costs money like Opus 5.5. See [Testing with replay](testing-with-replay.md).

## What can go wrong

- **`BudgetExceeded` on the very first call.** The reservation includes all of `max_tokens`. A `jl.Budget(usd=0.25)` refused a single `claude-opus-5-5` call at the defaults: `needs up to $0.401919 in the worst case, only $0.250000 left`. Lower `max_tokens`, turn off fallbacks, or raise the budget.
- **`NoPrice`.** The model isn't in the table and a money budget is set. Pass `prices=`.
- **`EffectFailed` with `error_type="ModelRefused"`.** The model declined, and so did any fallback.
- **`EffectFailed` with `error_type="ValidationError"`.** Typed output didn't match the schema.
- **Errors from the SDK** (rate limits, network, bad requests) surface as `jl.EffectFailed`, with the original exception as `__cause__` in a live run. Retries are the client's job: set `max_retries` on the client.
- **`Divergence` in replay after changing the adapter.** The request is recorded, so a different `model`, `max_tokens`, `fallbacks` or system prompt is a different call. That's intended.
- **Prices drift.** The table is a snapshot. A provider bill higher than the reservation is charged and flagged as an overshoot in the journal, never hidden. See [Budgets](../concepts/budgets.md).
