# Errors reference

Every Jackline exception: when it is raised, what it carries, and how to handle it.

All classes are available at the top level (`jl.BudgetExceeded`) and in `jackline.errors` in Python, and from the TypeScript package. `UnmediatedCall` is raised by strict mode in both hosts. The messages quoted below were produced by running the code.

## Hierarchy

```text
Exception
└── JacklineError
    ├── Refused                       # the kernel refused; nothing ran or was charged
    │   ├── BudgetExceeded
    │   │   ├── DeadlineExceeded
    │   │   └── ContextTooLarge
    │   ├── NoPrice
    │   ├── OversizedInput
    │   ├── CapabilityError
    │   │   └── ManifestChanged
    │   ├── PolicyViolation
    │   │   └── ApprovalRequired
    │   ├── ApprovalDenied
    │   ├── ApprovalExpired
    │   └── EndorsementFailed
    ├── EffectFailed                  # a model or tool raised
    ├── UnmediatedCall                # strict mode refused a direct host socket
    ├── HandleMisuse                  # also a TypeError
    ├── StepLimit
    ├── Divergence
    ├── JournalTampered
    ├── RunExists
    ├── RunNotFound
    ├── RunFinished
    └── CodeChanged
```

`jackline.models.ModelRefused` is a plain `Exception` raised inside the Anthropic adapter; your agent sees it as `EffectFailed`.

## Where errors surface

There are two places an error can appear.

**Inside the agent.** Refusals, `EffectFailed`, `HandleMisuse` and `StepLimit` are raised at the call that caused them, so the agent can catch them and carry on. If the agent doesn't catch one, `jl.start`/`jl.resume` don't raise it: they return a `RunResult` with `status="failed"` and the exception in `result.error`.

```python
result = await jl.start(agent, journal="runs.db")
if result.status == "failed" and isinstance(result.error, jl.Refused):
    print(result.error.code, result.error.message)
```

**From `jl.start`, `jl.replay`, `jl.resume`, `jl.resolve` or `jl.journal.*` directly.** `Divergence`, `RunExists`, `RunNotFound`, `RunFinished`, `CodeChanged` and `JournalTampered` are raised to the caller, not returned in the result. `ValueError` and `TypeError` are raised for invalid configuration (an unknown policy rule, a negative budget, an argument that can't be recorded).

An agent that returns something that can't be recorded gets `status="failed"` with a `TypeError` in `result.error`.

## `JacklineError`

Base class for every Jackline error. Catch it to handle anything Jackline raises. Kernel errors with no dedicated class (for example an unknown in-doubt identity passed to `jl.resolve`, or a SQLite error) are raised as plain `JacklineError`.

## `Refused`

The kernel refused an effect before it ran. Nothing was sent and nothing was charged. Effect refusals are journaled as `refused` entries and a replay raises the same refusal at the same point. (Refusals of `run.grant`, `cap.narrow` and `run.endorse` are raised but not journaled; a refused `run.spawn` is journaled.)

| Attribute | Type | Meaning |
|---|---|---|
| `code` | `str` | Machine-readable reason (see the table below). |
| `message` | `str` | Human-readable explanation. Also `str(exc)`. |
| `dimension` | `str \| None` | For budget refusals: `usd_micros`, `input_tokens`, `output_tokens`, `steps` or `approvals`. |
| `needed` | `int \| None` | Worst-case amount the call needed, in the dimension's unit (micro-dollars for money). |
| `available` | `int \| None` | What was left. |
| `findings` | `list[dict]` | For policy and approval refusals: `{"rule", "rule_index", "why"}` per rule that fired. |
| `model_message` | `str` | Fixed text to tell a model about the refusal. Never contains argument values. |
| `identity` | `str \| None` | The call identity, like `"root#3"`. `None` for refusals of `grant`, `narrow`, `spawn` and `endorse`. |

### Refusal codes

| `code` | Class | `model_message` |
|---|---|---|
| `budget` | `BudgetExceeded` | Refused: this run's budget doesn't allow that call. Don't retry it; finish with what you have. |
| `deadline` | `DeadlineExceeded` | Refused: this run is out of time. Stop and give your final answer now. |
| `context_too_large` | `ContextTooLarge` | Refused: too much input. Work with less context. |
| `oversized_input` | `OversizedInput` | Refused: too much input. Work with less context. |
| `no_price` | `NoPrice` | Refused: that action isn't allowed. |
| `capability` | `CapabilityError` | Refused: that tool isn't available for this call. |
| `manifest_changed` | `ManifestChanged` | Refused: that tool isn't available for this call. |
| `policy` | `PolicyViolation` | Refused by policy: that action isn't allowed in this context. Don't retry it in another form. |
| `approval_required` | `ApprovalRequired` | Refused: a human did not approve that action. Don't retry it. |
| `approval_denied` | `ApprovalDenied` | Refused: a human did not approve that action. Don't retry it. |
| `approval_expired` | `ApprovalExpired` | Refused: a human did not approve that action. Don't retry it. |
| `endorsement_failed` | `EndorsementFailed` | Refused: that action isn't allowed. |

`run.agent` sends `model_message` to the model as the tool result when a call it proposed is refused.

**Handling.** Catch `jl.Refused` around a call when the agent can sensibly continue without it. Don't retry the same call: it will be refused again, and a model that retries "in another form" is what the policy is there to stop.

```python
try:
    await run.call(issue_refund, order_id=oid, amount=amount)
except jl.Refused as exc:
    return f"Couldn't refund automatically ({exc.code}); a person will follow up."
```

## Budget refusals

### `BudgetExceeded`

The call's worst-case cost doesn't fit in what is left of the run's (or a sub-run's, or an ancestor's) budget. Also raised when a sub-run's slice doesn't fit (`run.spawn`), and when a call needs a human but `Budget(approvals=...)` is used up (`dimension="approvals"`).

```text
budget exceeded (steps): `search` needs up to 1 in the worst case, only 0 left
budget exceeded (money): `mock:mock` needs up to $2.001530 in the worst case, only $0.010000 left
`refund` needs a human's approval, but this run has used all 0 of its approvals
```

**Handling.** Finish with what you have. If calls are refused far below the real spend, the reservation is too pessimistic: lower `max_tokens`, or use `count_tokens=True` on the Anthropic adapter for a tighter input bound. See [troubleshooting](../troubleshooting.md#budgetexceeded-when-the-run-has-barely-spent-anything).

### `DeadlineExceeded`

Subclass of `BudgetExceeded`. The run's deadline (`Budget(minutes=..., seconds=...)`) has passed, or a call was still running when it passed and was cancelled. In the second case the call was started, so it is journaled as a failed result, not a refusal; `model_message` is the same "out of time" text either way. A `TimeoutError` raised by the tool itself is not a deadline: it is an `EffectFailed` with `error_type == "TimeoutError"`.

```text
the run's deadline passed 52 ms ago
`slow` was still running at the run's deadline
```

**Handling.** Stop and return a partial answer. A cancelled tool may have done part of its work; make tools that matter idempotent.

### `ContextTooLarge`

Subclass of `BudgetExceeded`. The LLM call's input bound exceeds `Budget(context_tokens=...)`. `needed` is the bound, `available` the limit.

```text
this call's input may reach 306 tokens, above the per-call limit of 10
```

**Handling.** Send less: summarise earlier turns, or pass a field of a handle instead of the whole value. The default input bound is one token per byte, so a limit set in real tokens is reached about 3 to 4 times early; consider `count_tokens=True`.

## Other refusals

### `NoPrice`

A money budget is set but the model has no price, so the call's cost can't be bounded.

```text
no price is known for model `my-model`, so a money budget can't be enforced; add it with prices={...}
```

**Handling.** Pass `prices={"my-model": {"input": 1.0, "output": 4.0}}` (dollars per million tokens) to `jl.start`.

### `OversizedInput`

A tool result larger than `Budget(max_tool_result_tokens=...)` was passed to `run.llm`. The tool call itself succeeded; the result is kept out of model context.

```text
a tool result (value 0) is larger than max_tool_result_tokens (5) and can't go into model context; trim it first
```

**Handling.** Pass a smaller part of the result (`handle.field("summary")`), or trim it with another tool.

### `CapabilityError`

The tool wasn't granted, or the call is outside what its capability allows.

```text
`other` isn't among this run's grants; add it to jl.start(grants=[...])
`refund` can't be called: its capability allows 1 call and they've been used
`refund` can't be called: argument `amount` = 500 must be at most 100
a sub-run can't grant `search` itself; pass it a capability with spawn(grants=[...])
```

Also raised when a capability has expired, belongs to another run or sub-run, or is passed to `spawn` by a run that doesn't hold it. Granting new tools mid-run with approval isn't implemented; the first message above says otherwise.

**Handling.** Usually a configuration mistake: add the tool to `jl.start(grants=...)`, pass the capability to the sub-run, or widen the narrowing deliberately.

### `ManifestChanged`

Subclass of `CapabilityError`. A pinned tool (an MCP tool) changed its name, description or input schema, or disappeared, since it was granted.

```text
`mcp:chat/send` changed since it was granted (its name, description or schema differs from the pinned version); grant it again to accept the change
```

**Handling.** Review the change. If you accept it, call `run.grant(tool)` again (only the top-level run can).

### `PolicyViolation`

A policy rule refused the call. `findings` lists every rule that fired. `explain()` returns the message plus a hint:

```text
refused by policy: `refund`
  - requires_trusted(refund): the decision to call `refund` was made in an untrusted context (untrusted, private, from search@root#0)

To allow it: trust the data first (run.endorse with a check), get the value from a trusted
tool instead, or change the rule (for example otherwise='approve').
```

**Handling.** Read the `sources` in the finding to see which value made the call untrusted. Then pass handles instead of revealing them, endorse the value with a trusted check, or change the rule. See the [policy rules reference](policy-rules.md).

### `ApprovalRequired`

Subclass of `PolicyViolation`. A rule (or `cap.requiring_approval()`) wants a human, but no `approver` was given to `jl.start`/`jl.resume`.

```text
`refund` needs a human's approval, and this run has no approver; pass approver= to jl.start or jl.resume
  - requires_trusted(refund, otherwise=approve): the decision to call `refund` was made in an untrusted context (untrusted, private, from search@root#0)
```

**Handling.** Pass `approver=` (a function, or `jl.approvals.pause()` to pause the run).

### `ApprovalDenied`

A human returned `jl.deny(...)`.

```text
`refund` was denied by bob: no way
```

**Handling.** Treat it as final for this call.

### `ApprovalExpired`

The decision came after the request's expiry (`Budget(approval_ttl=...)`, default 24 hours).

```text
the approval request for `refund` expired before anyone decided
```

**Handling.** Start a new run, or raise `approval_ttl` if humans need longer.

### `EndorsementFailed`

`run.endorse(..., check=...)` was refused: the check's result wasn't labelled trusted, or wasn't exactly `True`.

```text
can't endorse the value: `says_no@root#1` returned false for "r", so it stays untrusted
```

**Handling.** If the check returned `False`, the value really is unverified. If the message says the check's result isn't trusted, declare the check tool `output=jl.trusted(independent_of_args=True)`.

## Effect and usage errors

### `EffectFailed`

An LLM call or tool raised an exception, or returned a value that can't be recorded. The failure is journaled, and a replay raises an identical `EffectFailed` at the same point, so error handling replays faithfully.

| Attribute | Meaning |
|---|---|
| `error_type` | The original exception's class name, e.g. `"ValueError"`, `"ModelRefused"`, `"TypeError"`. |
| `message` | The original message. |
| `identity` | The call identity. |
| `__cause__` | The original exception, in a live run only (not in replay). |

```text
ValueError at root#0: kaput
TypeError at root#0: can't record a value of type object; return plain data, a pydantic model or a dataclass
```

**Handling.** Branch on `error_type`, not on `__cause__`, so the code behaves the same in replay. `run.agent` tells the model only `The tool failed (<error_type>).`, because the message may contain outside content.

### `UnmediatedCall`

Raised by `with jl.strict():` (or `jl.strict("refuse")`) in Python, or
`jl.strict(fn)` in TypeScript, when host code outside a Jackline-mediated effect
opens a network socket, resolves a hostname, starts a subprocess or multiprocessing process (including via `posix` aliases or `forkpty`), or (in TypeScript) creates a worker thread. Warn mode (`jl.strict("warn")` in Python,
`jl.strict(fn, { mode: "warn" })` in TypeScript) emits `UnmediatedCallWarning`
(a `UserWarning`) or a Node process warning with code
`JACKLINE_UNMEDIATED_CALL` instead and lets the operation continue. Call the
service through a tool or model adapter instead.

### `HandleMisuse`

Also a `TypeError`. A handle was used as a plain value (`str(h)`, `if h:`, `len(h)`, `for x in h`, f-string formatting), or used in a run other than the one that produced it.

```text
this is a jackline Handle, not a plain value; read it with run.reveal(handle)
```

**Handling.** Pass the handle along as is, take parts with `h.field`/`h["x"]`/`h.x`, or read it with `run.reveal(h)`.

### `StepLimit`

`run.agent` made `max_steps` model calls and the model was still calling tools.

```text
run.agent() made 2 model calls and the model was still calling tools
```

**Handling.** Raise `max_steps`, or treat it as the model looping.

## Replay and run lifecycle

### `Divergence`

A replay (or a resume without `allow_code_change`) doesn't match the recording. The message names the first mismatch:

| Case | Message |
|---|---|
| Different arguments | ``replay diverged at root#1: `read_email` was called with different arguments`` followed by `recorded:` and `this run:` lines (each truncated to 300 characters) |
| Different tool | ``replay diverged at root#2: the recording called `a`, this run called `b` `` |
| Extra call | ``replay diverged at root#0: this run made a host call to `now`, but the recording has no call at that position`` |
| Call never finished in the recording | ``replay diverged at root#3: the recorded run started `pay` but never recorded its result (it may have crashed mid-call)`` |
| Calls never made | `replay diverged: this run finished without making recorded calls: root#4, root#5` |
| Different return value | `replay diverged: every call matched, but the agent returned a different result than the recording` |
| Changed call in place of an irreversible one that happened (`allow_code_change=True`) | ``replay diverged at root#1: the recorded irreversible call to `pay` went through, and this run's call there is different (`pay`)`` followed by `recorded:`/`this run:` lines and what to do |

Raised from `jl.replay`/`jl.resume`, not returned in the result.

**Handling.** Find the call in `jackline show RUN`. Common causes are listed in [troubleshooting](../troubleshooting.md#divergence-on-replay): unrecorded nondeterminism (`time.time()`, `random`, `asyncio.gather`, dict ordering built from sets), changed code or prompts, or a recording of a crashed run.

### `JournalTampered`

The run's hash chain doesn't verify: an entry was edited, removed or reordered.

```text
the journal for run `demo-1` is damaged or was edited, starting at entry 3
```

Raised by `jl.replay`, `jl.resume`, `jl.resolve`, `jl.journal.entries` and the CLI. **Handling.** Don't trust the run's record from that entry on. Restore the journal from a backup. See [journal format](journal-format.md#verification) for what the chain does and doesn't detect.

### `RunExists`

`jl.start` was given a `run_id` already in the journal, or a run is resumed or resolved while it is open in the same journal object.

```text
run `dup` already exists in this journal; continue it with jl.resume, or start a new run with another run_id
```

### `RunNotFound`

The run ID isn't in the journal. Check `--journal`/`journal=`: a mistyped path creates a new, empty journal.

```text
run `nope` is not in this journal
```

### `RunFinished`

`jl.resume` was called on a run that ended `completed` or `failed`. Only paused, in-doubt and crashed runs can be resumed.

```text
run `dup` already finished with status `completed`; only paused, in-doubt or crashed runs can be resumed
```

**Handling.** Start a new run.

### `CodeChanged`

`jl.resume` was given a `code_version` different from the recorded one.

```text
run `c1` was recorded with code v1, but this is v2; resume with allow_code_change=True to continue anyway
```

**Handling.** Resume with the old code, or pass `allow_code_change=True` and check `result.mismatches`. See [troubleshooting](../troubleshooting.md#codechanged-on-resume).
