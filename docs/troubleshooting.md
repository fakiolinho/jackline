# Troubleshooting

Common errors, what causes them, and how to fix them.

For the full list of exceptions and their attributes, see the [errors reference](reference/errors.md). To see why a specific call was refused, run `jackline --journal runs.db explain RUN root#3` (see the [CLI reference](reference/cli.md)).

## Runs and refusals

### The run returned `status="failed"` but nothing was raised

That is by design. Exceptions inside the agent, including refusals it doesn't catch, end the run with `status="failed"` and the exception in `result.error`. Check it:

```python
result = await jl.start(agent, journal="runs.db")
if result.status != "completed":
    print(result.status, repr(result.error))
```

Only `Divergence`, `RunExists`, `RunNotFound`, `RunFinished`, `CodeChanged`, `JournalTampered`, and configuration errors (`ValueError`, `TypeError`) are raised from `jl.start`/`jl.replay`/`jl.resume` directly.

### A call was `Refused` and I don't know why

Every refusal says why. Print `exc.message` (or `str(exc)`), or for a policy refusal `exc.explain()`. From the command line:

```text
$ jackline --journal runs.db show RUN        # find the REFUSED line and its identity
$ jackline --journal runs.db explain RUN root#4
```

`exc.code` tells you which family it is: `budget`, `deadline`, `context_too_large`, `oversized_input`, `no_price`, `capability`, `manifest_changed`, `policy`, `approval_required`, `approval_denied`, `approval_expired` or `endorsement_failed`.

### `BudgetExceeded` when the run has barely spent anything

The kernel reserves each call's **worst case** before it runs, and the worst case is deliberately pessimistic:

- Input tokens are estimated at one token per byte of the request's JSON, plus framing. Real tokens are several bytes each, so this overestimates by roughly 3 to 4 times.
- Input is priced at the cache-write rate, the most expensive way it can be billed.
- Output is priced as if the model used all of `max_tokens`. The Anthropic adapter's default is `max_tokens=16000`.
- With server-side fallbacks on, prices are at least $5/$25 per million tokens, since another model may answer.

So a $0.01 budget refuses a call that would actually cost $0.001. Look at `exc.needed` and `exc.available` (micro-dollars for money), then:

- set `max_tokens` to what you need, per call or on the adapter;
- use `jl.models.anthropic(client, model=..., count_tokens=True)` for an exact input count (one extra API request per call);
- turn fallbacks off with `fallbacks=None` if you don't need them;
- raise the budget. Unused reservations are released after each call, so you are only charged the actual cost.

If `exc.dimension == "steps"`, the run made as many LLM and tool calls as `Budget(steps=...)` allows. If it is `"approvals"`, the run has asked a human as often as `Budget(approvals=...)` allows.

### `NoPrice`: no price is known for model ...

You set `Budget(usd=...)` and called a model that isn't in the built-in price table, so its cost can't be bounded. Pass prices in dollars per million tokens:

```python
await jl.start(agent, budget=jl.Budget(usd=1.0),
               prices={"my-model": {"input": 1.0, "output": 4.0}})
```

For a mock model, either drop `price_as=` or use a model ID from the table, e.g. `price_as="claude-haiku-5-5"`.

### `ContextTooLarge` or `OversizedInput`

- `ContextTooLarge`: the call's input bound is above `Budget(context_tokens=...)`. Remember the default bound is one token per byte, so set the limit with that in mind, or use `count_tokens=True`.
- `OversizedInput`: a tool result larger than `Budget(max_tool_result_tokens=...)` was put into a prompt. Pass a smaller field of it (`page.summary` instead of `page`), or trim it in a tool.

### `DeadlineExceeded`

The run's deadline (`minutes` + `seconds`) has passed, or a call was still running when it did. Synchronous and async tools are both cut off at the deadline; Python cannot kill a thread, so a synchronous (`def`) tool may keep running late in the background, but the run stops waiting, records the deadline failure, and later calls are refused. Prefer `async` tools for cancellable long-running work.

### Every tool call is refused after my code reads something

Revealing a value raises the run's context label, and it never goes down. After `run.reveal(email)` on untrusted content, every later call is decided in an untrusted context, so `requires_trusted` refuses consequential tools for the rest of the run. This is the guarantee working, but you can often avoid it:

- **Don't reveal what you only pass along.** `await run.llm(model, [jl.user(email.body)])` keeps your context clean; `run.reveal(email.body)` doesn't.
- **Pass trusted handles unmodified.** `amount=order.total` keeps the order's trusted label; `amount=float(run.reveal(order.total))` gets the context label.
- **Label per field.** `output=jl.fields(customer_id=jl.trusted(), body=jl.untrusted())` keeps the trusted fields trusted.
- **Endorse after a check.** `await run.endorse(h, check=verifier, ..., reason=...)` with a verifier declared `jl.trusted(independent_of_args=True)`.
- **Ask a human instead of refusing**: `jl.requires_trusted("tool", otherwise="approve")`.

`jackline explain RUN CALL` shows the sources that made the context untrusted (`from read_email@root#1, ...`).

### `CapabilityError`: isn't among this run's grants

The tool isn't matched by `jl.start(grants=[...])`. Add the tool or a matching pattern (`"search_*"`).

### `CapabilityError`: a sub-run can't grant ...

Sub-runs can't grant tools, and calling a `Tool` directly grants it implicitly. Grant it in the parent and pass the capability:

```python
cap = run.grant(search)
async with run.spawn(jl.Budget(steps=5), grants=[cap]) as child:
    await child.call(search, q="x")        # uses the capability passed in
```

### `ManifestChanged` on an MCP tool

The MCP server changed the tool's name, description or schema (or removed it) after you granted it. Review the change; if it is fine, grant the tool again with `run.grant(tool)`.

### `ApprovalRequired`, although approvals are implemented

A rule (or `cap.requiring_approval()`) wants a human and the run has no `approver`. Pass one:

```python
await jl.start(agent, policy=policy, approver=jl.approvals.pause())   # or your own function
```

### `TypeError: 'Decision' object is not callable`

You passed `approver=jl.pause()`. `jl.pause()` is a decision for use inside your own approver; the approver that always pauses is `jl.approvals.pause()`.

### `HandleMisuse`

You used a handle as a plain value: `str(h)`, `f"{h}"`, `if h:`, `len(h)`, `for x in h`. Pass it as is into prompts and tool arguments, take parts with `h.field`/`h["field"]`, or read it with `run.reveal(h)`. Also raised when a handle from one run is used in another.

### `TypeError: can't record a value of type ...`

Agent arguments, tool return values and the agent's return value must be plain data: `dict` with string keys, `list`, `tuple`, `str`, `int` (64-bit), `float` (not NaN or infinity), `bool`, `None`, or a pydantic model or dataclass. Models and clients should be closed over, not passed as agent arguments. A tool that returns something else fails with `EffectFailed` (`error_type == "TypeError"`).

## Replay

### `Divergence` on replay

The agent asked for a different call than the recording has at that position. The message names the call identity and shows both versions:

```text
replay diverged at root#1: `read_email` was called with different arguments
  recorded: {"id":7}
  this run: {"id":8}
```

Common causes:

| Cause | Fix |
|---|---|
| `time.time()`, `datetime.now()`, `random`, `uuid.uuid4()` in agent code | Use `run.now()`, `run.random()`, `run.uuid()`. |
| `asyncio.gather` | Use `run.gather`, which gives each branch a stable identity. |
| Iterating over a `set` of strings to build a prompt or arguments | Sort it. String hashing is randomised per process, so set order changes between runs. |
| You changed a prompt, a tool argument, the model ID, `max_tokens` or other request options | Expected: the recording no longer matches. Record a new run. |
| A different pydantic version changed `output=` schemas | The JSON Schema is part of the request. Pin pydantic. |
| The agent returns a different value | `every call matched, but the agent returned a different result`. Make the return value depend only on revealed results. |
| The recorded run crashed mid-call | `the recorded run started X but never recorded its result`. Resume the run first, or replay a run that finished. |
| A call was skipped | `this run finished without making recorded calls`. A branch in your code went the other way. |

Run `jackline check PATH` to find nondeterministic calls in agent functions.

### `jackline replay` can't find my agent

The agent is given as `module:function` and imported with the current directory on `sys.path`. Run the command from your project root, use the dotted module path (`myapp.agents:support`), and make sure importing the module doesn't run anything: guard scripts with `if __name__ == "__main__":`.

### `jackline verify` fails for a run I didn't expect

`verify` replays every completed or failed run in the journal with the same agent function. Runs recorded by a different agent will diverge. Keep one journal per agent.

## Resume

### `CodeChanged` on resume

The run was recorded with one `code_version` and you resumed with another:

```text
run `c1` was recorded with code v1, but this is v2; resume with allow_code_change=True to continue anyway
```

Either resume with the code that recorded the run, or opt in:

```python
r = await jl.resume(agent, "c1", journal="runs.db", code_version="git", allow_code_change=True)
print(r.mismatches)   # calls that no longer matched; they ran live instead of reusing old results
```

With `allow_code_change=True`, a changed call never reuses a stale recorded result. It runs live, except where the recorded call was irreversible and may have happened: then the resume stops with `Divergence` (or asks `reconcile` first, if the call was in doubt). Read `r.mismatches`.

The check only happens when both the recorded and the current `code_version` are set. Resuming without `code_version` skips it.

### The run stopped with `status="in_doubt"`

An irreversible call was cut off by a crash, so nobody knows whether it happened, and Jackline won't re-run it automatically. `result.in_doubt` lists it:

```python
{'status': 'in_doubt', 'identity': 'root#0', 'target': 'pay', 'args': {'amount': 10.0},
 'idempotency_key': '5929a157991a971d04d2d4817bfa206b'}
```

To settle it:

1. Check the outside system, using the `idempotency_key` if the tool passed it on.
2. Record the answer:

    ```python
    jl.resolve("pay-7", "root#0", committed=True, value={"paid": 10.0}, by="ops@corp.com", journal="runs.db")
    # or committed=False if it didn't happen; it will then run again with the same idempotency key
    ```

3. Resume: `await jl.resume(agent, "pay-7", journal="runs.db")`.

To settle these automatically in future, give the tool a `reconcile` function that returns `jl.committed(...)`, `jl.not_committed()` or `jl.unknown()`. See [crash recovery](guides/crash-recovery.md).

### `RunFinished` when resuming

Only paused, in-doubt and crashed runs can be resumed. A run that ended `completed` or `failed` is final; start a new run.

### Resume asks for the same approval again

A decision passed in `approvals=` applies only if the call is exactly what the human saw, with the same arguments and labels, and only for its ID (`result.pending[i].id`, like `"root#5"`). Unknown IDs are ignored silently. If your code changed the call, the human is asked again; that is deliberate.

### `RunExists` when starting

The `run_id` is already in the journal. Use a new ID, or `jl.resume` to continue the existing run.

## Journals

### `RunNotFound`, or `jackline runs` says "No runs in this journal."

Check the path. From Python, opening a journal path that doesn't exist creates an empty one, so a typo gives an empty journal rather than an error. The default is `jackline.db` in the current directory. The CLI refuses a missing path (`error: no journal at ...`). With the CLI, `--journal` must come before the command: `jackline --journal runs.db show RUN`.

### `JournalTampered`

The run's hash chain doesn't verify from the entry named in the message: an entry was edited, removed or reordered, or the file is damaged. Restore the journal from a backup; don't trust that run's record from that entry on. See [what the chain does and doesn't detect](reference/journal-format.md#verification).

### `jackline runs` shows `crashed or running`

The run has no `run_ended` entry. Either its process is still running, or it crashed (or its journal was truncated). If you are sure the process is gone, `jl.resume` it.

## Building from source (contributors)

### Setup

You need Rust (stable), [uv](https://docs.astral.sh/uv/) and Python 3.11 or later:

```bash
uv venv --python 3.12
uv pip install maturin pytest pytest-asyncio pydantic anthropic
.venv/bin/maturin develop --uv
.venv/bin/pytest
cargo test --workspace --exclude jackline-py
```

### `ModuleNotFoundError: No module named 'jackline._jackline'`

The compiled kernel hasn't been built into the environment. Run `.venv/bin/maturin develop --uv` from the repository root, with the same virtual environment you run Python from.

### My Rust change has no effect in Python

The extension is a compiled binary. Rebuild it with `maturin develop` after every change under `crates/`.

### `cargo test` fails on `jackline-py`

The Python binding is built as a PyO3 extension module, which isn't meant to be linked into a standalone test binary. Exclude it: `cargo test --workspace --exclude jackline-py`. Its behaviour is covered by the Python tests.

### `AttributeError: module 'asyncio' has no attribute 'timeout'`

You are on Python 3.10 or older. Jackline needs 3.11 or later.

### Async tests don't run

Tests use `pytest-asyncio` in auto mode (set in `pyproject.toml`). Install it in the same environment as pytest.

### Lint failures in CI

CI runs `pre-commit` (rustfmt, clippy, ruff, taplo, prettier and file hygiene). Run `uvx pre-commit run --all-files` locally before pushing.
