# Journal and replay

Every run writes a journal: an append-only, hash-chained log of everything the agent did, written ahead of each call. This page shows what is in it, how edits are detected, how calls are identified, and how replay re-runs a recorded agent offline with zero external calls and fails loudly on any change.

## What a journal looks like

Run the agent from the [Quickstart](../getting-started/quickstart.md), then read its journal from Python:

```python
import jackline as jl

for e in jl.journal.entries("quickstart-1", journal="runs.db"):
    print(e["seq"], e["kind"], e["hash"][:12])
```

```text
0 run_started fc292f9d42a9
1 grant_issued f0b5445ea6e0
2 intent da220a750010
3 result 593c1767a818
4 intent da6ec1fac68f
5 result ce54f98c32a5
6 reveal b27e049ea66d
7 run_ended 40384f37e924
```

Each entry is a dict. An `intent` entry for the model call has these fields:

```python
intent = next(e for e in entries if e["kind"] == "intent" and e["effect_kind"] == "llm")
sorted(intent)
# ['account', 'args', 'call_label', 'capability', 'cost_bound', 'digest', 'effect_class', 'effect_id',
#  'effect_kind', 'hash', 'idempotency_key', 'identity', 'kind', 'mocked', 'seq', 'target']
intent["mocked"], intent["effect_class"], intent["identity"]
# (True, 'read_only', {'seq': 1, 'task_path': 'root'})
```

`mocked` is `True` because the call was answered by `jackline.mock`. Mocked calls go through every check and are journaled like real ones, just marked, so a test exercises the same budgets, capabilities and policies as production.

`jackline show RUN` prints the same journal as a timeline, and `jackline explain RUN root#1` shows everything about one call. See the [CLI reference](../reference/cli.md).

### Entry kinds

| Kind | Written when |
|---|---|
| `run_started` | The run starts: arguments, budget, grants, policy, code version. |
| `grant_issued` | A capability is granted or narrowed. |
| `intent` | Before an allowed effect runs. Durable before execution. |
| `result` | After it completes: the value or error, its labels, the actual cost. `overshoot` is set if the actual cost exceeded the reservation. |
| `refused` | A check refused an effect, with the reason. |
| `approval_requested`, `approval_decided` | Around every human approval. |
| `reveal` | Host code read a value; the run's context label rose. |
| `relabel` | An `endorse` or `declassify`, with its reason. |
| `sub_run_started`, `sub_run_ended` | Around a sub-agent. |
| `resumed` | A run continued after a crash or pause. |
| `in_doubt_resolved` | An irreversible call cut off by a crash was settled. |
| `run_ended` | Final status and spend. |

The [journal format reference](../reference/journal-format.md) lists every field.

## Written ahead

The `intent` entry is on disk before your tool or model is called. If the process dies mid-call, the journal shows an intent with no result. That is exactly how [resume](resume.md) knows a call was in flight, and why it can refuse to repeat an irreversible one.

## Tamper-evident

Each entry's hash covers the previous entry's hash, so the entries form a chain. Edit any entry and the chain breaks from that point on:

```python
import shutil, sqlite3
import jackline as jl

shutil.copy("runs.db", "tampered.db")
with sqlite3.connect("tampered.db") as conn:
    conn.execute("UPDATE entries SET body = replace(body, 'delivered', 'refunded') WHERE kind = 'result'")

jl.journal.entries("quickstart-1", journal="tampered.db")
```

```text
_jackline.JournalTampered: the journal for run `quickstart-1` is damaged or was edited, starting at entry 3
```

Reading a tampered run raises `jl.JournalTampered`, and so does replaying or resuming it.

Reading a run also catches fields added to an entry and entries removed from the end of a run. Set `JACKLINE_JOURNAL_KEY` to sign each run's head, so that cutting a run short or rewriting it needs the key too (see the [journal format](../reference/journal-format.md#signing-run-heads-with-a-journal-key)).

!!! note "Tamper-evident, not tamper-proof"
    Verification detects edits to a run's entries. It doesn't stop someone with write access from deleting a whole run or the whole file, and it doesn't encrypt anything. The journal stores the full arguments and results of every call, including any personal or secret data they contain, so protect the file like the data in it.

## Where journals live

The `journal=` argument of `jl.start`, `jl.replay` and `jl.resume` takes a path to a SQLite file (default `jackline.db`), or an in-memory journal from `jl.journal.memory()` for tests. One file can hold many runs:

```python
jl.journal.runs(journal="runs.db")
# ['quickstart-1', 'run-df249d125605']
```

Run IDs are unique within a journal. Starting a run with an ID that already exists raises `jl.RunExists`.

## Call identity

Replay and resume match calls by **identity**, not by the order in which they finished. An identity is a task path plus a sequence number within that task: `root#3` is the fourth effect of the main task. `run.gather` gives each branch its own path by position, so parallel calls replay correctly however they finish:

```python
@jl.tool(effect="read_only")
async def search(query: str) -> list:
    await asyncio.sleep(0.01 if query == "a" else 0)   # "b" finishes first
    return [f"hit for {query}"]

@jl.tool(effect="read_only")
def flaky() -> str:
    raise ConnectionError("upstream refused the connection")

async def agent(run: jl.Run) -> dict:
    a, b = await run.gather(run.call(search, query="a"), run.call(search, query="b"))
    try:
        await run.call(flaky)
        flaky_result = "ok"
    except jl.EffectFailed as e:
        flaky_result = f"{e.error_type}: {e.message}"
    return {"a": run.reveal(a), "b": run.reveal(b), "at": run.now(), "id": run.uuid(),
            "dice": run.random(), "flaky": flaky_result}

live = await jl.start(agent, run_id="r", journal="j2.db")
again = await jl.replay(agent, "r", journal="j2.db")
print(live.value)
print(again.value == live.value)
for e in jl.journal.entries("r", journal="j2.db"):
    if e["kind"] == "intent":
        print(e["identity"], e["target"])
```

```text
{'a': ['hit for a'], 'b': ['hit for b'], 'at': 1796227318.680935, 'id': '4e3b78c0-da17-458a-89e3-7a3a9f892191', 'dice': 0.7011590879942373, 'flaky': 'ConnectionError: upstream refused the connection'}
True
{'seq': 0, 'task_path': 'root/0/0'} search
{'seq': 0, 'task_path': 'root/0/1'} search
{'seq': 0, 'task_path': 'root'} flaky
{'seq': 1, 'task_path': 'root'} now
{'seq': 2, 'task_path': 'root'} uuid
{'seq': 3, 'task_path': 'root'} random
```

Three things to notice:

- The two searches are `root/0/0` and `root/0/1`: branch 0 and branch 1 of the first gather, whatever order they finished in.
- The clock, the UUID and the random number are effects too. Replay returns the recorded values, so the replayed result is identical.
- The tool failure was recorded. In replay, `run.call(flaky)` raises the same `jl.EffectFailed` with the same type and message, so your error handling replays too.

This is why agent code must use `run.now()`, `run.random()`, `run.uuid()` and `run.gather()` instead of `time.time()`, `random`, `uuid4()` and `asyncio.gather()`. `jackline check PATH` finds the common mistakes.

## Replay

```python
again = await jl.replay(agent, "r", journal="runs.db")
```

`jl.replay` calls your agent function again with the recorded arguments. Every effect returns its recorded result, or raises its recorded refusal or failure. Nothing is executed: no model request, tool call or approval prompt leaves the process. Budget and policy decisions come from the recording too, so a replay refuses at the same point in the same way.

Replay raises `jl.Divergence` as soon as the code does something the recording doesn't match:

| What changed | Where replay stops |
|---|---|
| A call has different arguments (a prompt, a tool argument) | At that call, showing both versions. |
| A call is made that wasn't recorded | At that call. |
| A recorded call is never made | At the end of the run: `this run finished without making recorded calls: root#0` |
| The agent returns a different value | At the end of the run: `every call matched, but the agent returned a different result than the recording` |

For example, after changing the quickstart's system prompt:

```text
replay diverged at root#1: `mock:mock` was called with different arguments
  recorded: {"messages":[{"content":"Answer the customer in one sentence.","role":"system"},...]}
  this run: {"messages":[{"content":"Answer the customer in two sentences.","role":"system"},...]}
```

There is no "fall back to live calls" mode. Replay never quietly asks the model again, because models don't give the same answer twice, even at temperature 0.

### What replay checks, and what it doesn't

Replay checks that your code makes the same calls, with the same arguments and their labels, and returns the same result. It does **not** re-evaluate your current policy, capabilities or budget: it replays the decisions that were recorded. Loosening a capability limit or adding a policy rule won't make a replay diverge. To test a policy or capability change, start a fresh run with a mock model, as in step 6 of the [Tutorial](../getting-started/tutorial.md#step-6-replay-the-runs-as-tests).

### Replaying in tests and CI

The model and tool objects are never called during a replay, but your agent function still needs them to build its calls. A model's target (for example `mock:mock` or `anthropic:claude-opus-5-5`) is part of each call's arguments, so give replay a model with the same target. For a mock, any `jl.mock.model([])` will do.

```bash
jackline --journal runs.db replay mymodule:agent RUN_ID   # one run
jackline --journal runs.db verify mymodule:agent          # every finished run
```

Both exit with status 1 on divergence. `verify` replays every completed or failed run in the journal with the one agent you name, so keep a separate journal per agent. See [Testing with replay](../guides/testing-with-replay.md) and [CI](../guides/ci.md).

Runs that were paused and resumed, or that crashed and were resumed, replay as one continuous run.

## Related

- [Resume](resume.md): the journal is also what makes crash recovery safe.
- [Budgets](budgets.md): every intent records its reservation, every result its actual cost.
- [Journal format reference](../reference/journal-format.md)
