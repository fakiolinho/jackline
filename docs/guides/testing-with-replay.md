# Test agents with recorded runs

**What you'll do:** record runs of your agent into a journal file, replay them in pytest with zero model or tool calls, see the `Divergence` errors that catch changed behaviour, and write fast unit tests with scripted models.

**Prerequisites:**

- The [Quickstart](../getting-started/quickstart.md) done, and [Journal and replay](../concepts/journal-and-replay.md) read.
- `pytest` and `pytest-asyncio`.

## How replay works

`jl.replay(agent, run_id, journal=...)` runs your agent function again with the recorded arguments. Every `run.llm`, `run.call`, `run.now()` and so on is matched against the recording by its position (`root#0`, `root#1`, ...) and gets the recorded result back. Nothing is executed. Budget and policy decisions are replayed too, refusals included.

Replay raises `jl.Divergence` when the code does something different from the recording:

- a call has different arguments, or targets a different tool or model;
- the code makes a call the recording doesn't have;
- the code finishes without making calls the recording has;
- every call matched, but the agent returned a different value.

So a recorded run is a regression test: it fails when a code change alters what the agent asks the world to do.

## 1. Lay out the project

```text
myapp/
  __init__.py
  agents.py
scripts/
  record.py
tests/
  fixtures/runs.db      # recorded runs, committed to git
  test_replay.py
pyproject.toml
```

`myapp/agents.py`. The model is a module-level setting so tests can swap it:

```python
import jackline as jl


@jl.tool(effect="read_only", output=jl.trusted())
def lookup_order(order_id: str) -> dict:
    return {"id": order_id, "total": 42.5, "status": "delivered"}


@jl.tool(effect="irreversible")
def send_reply(ticket_id: str, body: str) -> str:
    return "sent"


def default_model():
    # In production this is jl.models.anthropic(anthropic.AsyncAnthropic(), ...).
    return jl.mock.model(["Your order 1042 was delivered."], name="support")


MODEL = default_model()


async def support(run: jl.Run, ticket_id: str, order_id: str) -> str:
    order = await run.call(lookup_order, order_id=order_id)
    reply = await run.llm(MODEL, [jl.system("Answer in one sentence."), jl.user(order)])
    await run.call(send_reply, ticket_id=ticket_id, body=reply.text)
    return run.reveal(reply.text)
```

`pyproject.toml`:

```toml
[tool.pytest.ini_options]
asyncio_mode = "auto"
asyncio_default_fixture_loop_scope = "function"
pythonpath = ["."]
```

## 2. Record runs

Record each case once, with a stable `run_id`, into a journal file you commit:

```python
"""scripts/record.py: record golden runs. Re-run when behaviour changes on purpose."""
import asyncio
import os

import jackline as jl
from myapp import agents

DB = "tests/fixtures/runs.db"
CASES = {"delivered-1042": ("T-1", "1042")}


async def main():
    if os.path.exists(DB):
        os.remove(DB)
    for run_id, args in CASES.items():
        agents.MODEL = agents.default_model()
        result = await jl.start(agents.support, *args, run_id=run_id, journal=DB)
        print(run_id, result.status, result.value)


asyncio.run(main())
```

```console
$ python -m scripts.record
delivered-1042 completed Your order 1042 was delivered.
```

Record with the real model to capture real behaviour, or with scripted models for cases a real model rarely produces (an injection attempt, a malformed reply). Recording with a real model costs money once; replaying it is free forever.

Starting a run with a `run_id` that already exists raises `jl.RunExists`, which is why the script deletes the file first. (Its message says "resuming runs comes in a later version"; that is out of date, see [Crash recovery](crash-recovery.md).)

## 3. Replay in pytest

`tests/test_replay.py`:

```python
from pathlib import Path

import pytest

import jackline as jl
from myapp import agents

FIXTURES = Path(__file__).parent / "fixtures" / "runs.db"


class NoNetwork(jl.Model):
    """Fails the test if replay ever reaches a real model."""

    target = "mock:support"  # must match the recorded model's target

    async def execute(self, request):
        raise AssertionError("replay called the model")


@pytest.fixture
def offline(monkeypatch):
    monkeypatch.setattr(agents, "MODEL", NoNetwork())


@pytest.mark.parametrize("run_id", jl.journal.runs(journal=FIXTURES))
async def test_recorded_runs_replay(run_id, offline):
    result = await jl.replay(agents.support, run_id, journal=FIXTURES)
    assert result.status == "completed", result.error


async def test_a_changed_agent_is_caught(offline):
    async def changed(run: jl.Run, ticket_id: str, order_id: str) -> str:
        await run.call(agents.lookup_order, order_id="9917")   # not what was recorded
        return "?"

    with pytest.raises(jl.Divergence):
        await jl.replay(changed, "delivered-1042", journal=FIXTURES)
```

```console
$ pytest -q tests/test_replay.py
..                                                                       [100%]
2 passed in 0.03s
```

About the `NoNetwork` model:

- Replay never calls `execute`, so the assertion is a safety net, not something that should fire.
- Its `target` must equal the recorded model's target (`mock:support` here, `anthropic:claude-opus-5-5` for the Anthropic adapter). The target is part of the recorded call, so a different one is a `Divergence`.
- With the Anthropic adapter you can instead keep the real adapter, built with `anthropic.AsyncAnthropic()`. Constructing the client needs no API key, and replay never sends a request. Build it with the same `model`, `max_tokens` and `fallbacks` as when recording, because those are part of the request.

## 4. Read a Divergence

The message names the first call that differs and shows both versions. These are the four kinds, from replays of `delivered-1042`:

Different arguments (the test above):

```text
replay diverged at root#0: `lookup_order` was called with different arguments
  recorded: {"order_id":"1042"}
  this run: {"order_id":"9917"}
```

A changed prompt (the system message edited from "one sentence" to "two sentences"):

```text
replay diverged at root#1: `mock:support` was called with different arguments
  recorded: {"messages":[{"content":"Answer in one sentence.","role":"system"},{"content":{"id":"1042","status":"delivered","total":42.5},"role":"user"}]}
  this run: {"messages":[{"content":"Answer in two sentences.","role":"system"},{"content":{"id":"1042","status":"delivered","total":42.5},"role":"user"}]}
```

An extra call at the end:

```text
replay diverged at root#3: this run made a tool call to `lookup_order`, but the recording has no call at that position
```

Calls skipped:

```text
replay diverged this run finished without making recorded calls: root#1, root#2
```

A different return value:

```text
replay diverged every call matched, but the agent returned a different result than the recording
```

When you see one, decide which side is wrong. If the change was a bug, fix the code. If the change was intended (a better prompt, a new step), re-record with `python -m scripts.record` and commit the new `runs.db` in the same change, so reviewers see both.

## 5. Write unit tests with scripted models

For tests that don't need a recording, use `jl.mock.model` and an in-memory journal. Mocked calls go through the kernel like real ones: budgets, grants and policy all apply.

```python
async def test_with_a_fresh_mock_and_memory_journal():
    model = jl.mock.model(["Your order 1042 was delivered."], name="support")

    async def agent(run: jl.Run) -> str:
        reply = await run.llm(model, [jl.user("Where is order 1042?")])
        return run.reveal(reply.text)

    result = await jl.start(agent, journal=jl.journal.memory())
    assert result.value == "Your order 1042 was delivered."
    assert model.calls[0]["messages"] == [{"role": "user", "content": "Where is order 1042?"}]
```

What `jl.mock.model(responses, name="mock", price_as=None, max_tokens=1024)` accepts:

| Response | Meaning |
|---|---|
| `"text"` | A plain reply. |
| `jl.mock.tool_call("search_docs", query="x")` | A reply that calls one tool. For `run.agent` loops. |
| `{"text": ..., "usage": {"input_tokens": ..., "output_tokens": ...}}` | A full result with exact usage. |
| an exception instance | Raised, so the call fails with `jl.EffectFailed`. |

`model.calls` holds every request the mock received. A mock that runs out of responses raises `AssertionError`.

Useful fixtures for these tests:

```python
@pytest.fixture
def journal():
    return jl.journal.memory()


@pytest.fixture
def approve_all():
    return jl.approvals.always(jl.approve(by="test"))
```

- **Budgets:** `price_as="claude-opus-5-5"` makes the mock cost money like that model, so you can test that a loop stops at its budget. Without `usage` in a response, usage is estimated from the request size.
- **Approvals:** `jl.approvals.always(jl.approve(...))` or `jl.approvals.always(jl.deny("no"))` answer every request the same way.
- **Journal contents:** `jl.journal.entries(run_id, journal=db)` returns the entries, for assertions like "there was exactly one refusal".

## What can go wrong

- **`Divergence` on code that "didn't change".** Something non-deterministic ran inside the agent: `time.time()`, `random`, `uuid4()`, a dict built from a set, `asyncio.gather`. Use `run.now()`, `run.random()`, `run.uuid()`, `run.gather()`. Run `jackline check` on your code ([CI guide](ci.md)).
- **`Divergence` at an LLM call after upgrading a library.** If the adapter builds a different request, the call no longer matches. Re-record.
- **`jl.RunNotFound` or an empty parametrize list.** Wrong journal path. Note that opening a path that doesn't exist creates an empty journal instead of failing, so a typo gives you zero tests, not an error. Assert that `jl.journal.runs(...)` isn't empty.
- **`jl.RunExists` when recording.** Delete the old journal or use new run IDs.
- **Model arguments to the agent.** Agent arguments must be plain data (they are recorded). Pass models through module settings or closures, as above, not as arguments.
- **Paused runs replay to the pause.** Replaying a run that is waiting for approval returns status `paused` at the same call. `jackline verify` skips runs that aren't `completed` or `failed`.
