# Python API reference

Every public name in the `jackline` package, with its signature, behaviour, errors and a short example.

Signatures on this page were taken from the code with `inspect.signature` (Jackline `0.1.0-dev`). The package needs Python 3.11 or later. Import it as:

```python
import jackline as jl
```

Everything that touches the outside world is `async`. Agent functions are `async def agent(run, *args)`.

!!! note "Draft spec vs. this page"
    [`spec/python-api.md`](../spec/python-api.md) is the design draft. Where it and the code differ, this page follows the code. Names that appear only in the draft (for example `jl.readers.org`, `jl.journal.sqlite`, `jl.Label`, `jl.rule`) do not exist yet.

## Index

| Group | Names |
|---|---|
| [Running](#running) | `start`, `replay`, `resume`, `resolve`, `RunResult`, `Run`, `SubRun`, `user`, `assistant`, `system` |
| [Values and labels](#values-and-labels) | `Handle`, `trusted`, `untrusted`, `fields`, `LabelSpec`, `readers` |
| [Tools and capabilities](#tools-and-capabilities) | `tool`, `Tool`, `EffectContext`, `Capability`, `at_most`, `at_least`, `one_of`, `equals`, `prefix` |
| [Policy](#policy) | `Policy`, `requires_trusted`, `no_flow`, `approve_if_untrusted` |
| [Approvals and receipts](#approvals-and-receipts) | `ApprovalRequest`, `approve`, `deny`, `pause`, `approvals` module, `committed`, `not_committed`, `unknown` |
| [Budgets](#budgets) | `Budget`, `run.remaining`, `run.spent`, `prices=` |
| [Models](#models) | `Model`, `models` module (`Anthropic`, `anthropic`, `ModelRefused`), `mock` module |
| [MCP](#mcp) | `mcp` module (`connect`, `Server`) |
| [Journal](#journal) | `journal` module (`memory`, `entries`, `runs`) |
| [Errors](#errors) | `JacklineError` and its subclasses (full reference: [errors.md](errors.md)) |
| [Other](#other) | `__version__`, the `errors` and `policy` submodules |

---

## Running

### `jl.start`

```python
async def start(
    agent: Callable[..., Awaitable[Any]],
    *args: Any,
    run_id: str | None = None,
    journal: Any = "jackline.db",
    budget: Budget | None = None,
    prices: dict[str, dict[str, float]] | None = None,
    policy: Policy | None = None,
    grants: list[Tool | str] | None = None,
    approver: Approver | None = None,
    code_version: str | None = None,
) -> RunResult
```

Runs `agent(run, *args)` live and records everything it does in the journal.

| Parameter | Meaning |
|---|---|
| `agent` | `async def agent(run, *args)`. The first parameter is always the `Run`. |
| `*args` | The agent's arguments. They must be plain data (`dict`, `list`, `tuple`, `str`, `int`, `float`, `bool`, `None`, pydantic models or dataclasses), because they are recorded and passed again on replay and resume. Close over models and clients instead of passing them. |
| `run_id` | The run's ID in the journal. Default: `run-` plus 12 random hex characters. |
| `journal` | A file path (SQLite, created if missing) or a kernel from `jl.journal.memory()`. |
| `budget` | Hard limits, see [`jl.Budget`](#jlbudget). Default: no limits. |
| `prices` | Extra model prices in dollars per million tokens: `{"my-model": {"input": 1.0, "output": 4.0}}`. Optional keys `cache_write` (default 1.25 × input), `cache_write_1h` (default 2 × input) and `cache_read` (default 0.1 × input). Overrides the built-in table. |
| `policy` | Rules checked on every tool call, see [`jl.Policy`](#jlpolicy). |
| `grants` | Which tools the run may use: `Tool` objects or name patterns with `*` (for example `"search_*"`). `None` allows any tool declared with `@jl.tool`. |
| `approver` | Called when a call needs a human. Without one, such calls are refused with `ApprovalRequired`. See [approvals](#approvals-and-receipts). |
| `code_version` | Recorded in the journal and compared on resume. `"git"` records `git:<sha of HEAD>` (or `None` if `git` fails). |

**Returns** a [`RunResult`](#jlrunresult). Exceptions raised inside the agent, including refusals it does not catch, do not propagate: the result has `status="failed"` and `error` set.

**Raises**

- `RunExists` if `run_id` is already in the journal.
- `ValueError` for an invalid budget, price table or policy (for example an unknown rule name).
- `TypeError` if an argument isn't recordable.

```python
result = await jl.start(agent, "1042", run_id="t-77", journal="runs.db",
                        budget=jl.Budget(usd=0.50, minutes=2))
print(result.status, result.value, result.spent)
```

### `jl.replay`

```python
async def replay(agent: Callable[..., Awaitable[Any]], run_id: str, *, journal: Any = "jackline.db") -> RunResult
```

Runs the agent again against the recording, offline. No model, tool, clock or random call is executed: every effect returns its recorded result, and every recorded refusal is raised again at the same point. Replay never writes to the journal.

**Returns** a `RunResult` with the same status as the recording (a paused run replays to `paused`).

**Raises**

- `Divergence` at the first call that doesn't match the recording (a different target or arguments, or a call the recording doesn't have), at a call the recording started but never finished, or at the end if recorded calls were never made or the agent returned a different value.
- `RunNotFound` if the run isn't in the journal.
- `JournalTampered` if the hash chain is broken.

```python
again = await jl.replay(agent, "t-77", journal="runs.db")
assert again.value == result.value
```

### `jl.resume`

```python
async def resume(
    agent: Callable[..., Awaitable[Any]],
    run_id: str,
    *,
    journal: Any = "jackline.db",
    approver: Approver | None = None,
    approvals: dict[str, Any] | None = None,
    code_version: str | None = None,
    allow_code_change: bool = False,
) -> RunResult
```

Continues a run that crashed, paused for approval, or stopped in doubt. The agent runs again from the start with its recorded arguments:

- calls with a recorded result return it without running, and budgets continue from where they were;
- refusals are repeated;
- a `read_only` or `idempotent` call cut off by the crash runs again, with the same idempotency key;
- an `irreversible` call cut off by the crash is never re-run automatically. Its tool's `reconcile` function is asked; without a clear answer the run stops with `status="in_doubt"`;
- after the end of the recording, the run continues live and new entries are appended to the same journal.

| Parameter | Meaning |
|---|---|
| `approver` | Asked for any approval the resumed run needs. |
| `approvals` | Maps approval IDs (from `result.pending[i].id`) to `jl.approve(...)` or `jl.deny(...)`. A decision applies only if the call is exactly the one the human saw (same arguments and labels); otherwise the call is asked about again. IDs that don't match anything are ignored. |
| `code_version` | Compared with the recorded version. If both are set and differ, resuming is refused unless `allow_code_change=True`. If either is `None`, no comparison is made. |
| `allow_code_change` | Continue with changed code. A call that no longer matches its recording runs live instead of reusing the stale result, and is listed in `result.mismatches`. It never runs in place of a recorded irreversible call that happened: a completed one raises `Divergence`; an in-doubt one is reconciled first. |

**Raises**

- `RunFinished` if the run already ended with `completed` or `failed`.
- `CodeChanged` if the code version differs and `allow_code_change` is false.
- `RunNotFound`, `JournalTampered`.
- `Divergence` if the code changed in a way that doesn't match the recording (without `allow_code_change`), or, with it, if a changed call stands where a recorded irreversible call went through.

```python
paused = await jl.start(agent, policy=policy, approver=jl.approvals.pause(), journal="runs.db")
done = await jl.resume(agent, paused.run_id, journal="runs.db",
                       approvals={paused.pending[0].id: jl.approve(by="alice")})
```

!!! warning
    Jackline can't tell a crashed run from one still running in another process. Only resume a run once you know its process is gone.

### `jl.resolve`

```python
def resolve(run_id: str, identity: str, *, committed: bool, value: Any = None, by: str = "",
            journal: Any = "jackline.db") -> None
```

Settles an in-doubt call by hand, for example after checking with the payment provider. Synchronous. Writes an `in_doubt_resolved` entry (and, if `committed=True`, a `result` entry with `value`). The next `jl.resume` uses the answer.

| Parameter | Meaning |
|---|---|
| `identity` | The call's identity, from `result.in_doubt[i]["identity"]`, for example `"root#0"`. |
| `committed` | `True`: the call happened and `value` is its result; resume reuses it. `False`: it didn't happen; resume lets it run again, with the same idempotency key. |
| `value` | The call's result if it happened. Labelled untrusted and private. |
| `by` | Who decided. Journaled. |

**Raises** `JacklineError` ("no in-doubt call ...") if `identity` isn't an unfinished call in that run, `ValueError` if `identity` isn't shaped like `root/0/1#3`, `RunNotFound`, `JournalTampered`.

```python
r = await jl.resume(agent, "pay-7", journal="runs.db")
if r.status == "in_doubt":
    jl.resolve("pay-7", r.in_doubt[0]["identity"], committed=True,
               value={"paid": 10.0}, by="ops@corp.com", journal="runs.db")
    r = await jl.resume(agent, "pay-7", journal="runs.db")
```

### `jl.RunResult`

```python
@dataclass
class RunResult:
    value: Any
    status: Literal["completed", "failed", "paused", "in_doubt"]
    run_id: str
    error: BaseException | None = None
    spent: dict[str, Any] = {}
    pending: list[ApprovalRequest] = []
    in_doubt: list[dict[str, Any]] = []
    mismatches: list[str] = []
```

| Field | Meaning |
|---|---|
| `value` | What the agent returned (`completed` only; otherwise `None`). |
| `status` | `completed`; `failed` (the agent raised, or returned something that can't be recorded); `paused` (waiting for a human); `in_doubt` (an irreversible call's outcome is unknown after a crash). |
| `error` | The exception, for `failed`. |
| `spent` | `{"usd", "input_tokens", "output_tokens", "steps"}` for the whole run. |
| `pending` | For `paused`: the `ApprovalRequest`s waiting for a decision. |
| `in_doubt` | For `in_doubt`: dicts with `status`, `identity`, `target`, `args` and `idempotency_key`. |
| `mismatches` | For a resume with `allow_code_change=True`: a description of each call that no longer matched the recording. |

### `jl.Run`

One execution of an agent function, passed as its first argument. It is the only door to the outside world. Don't construct it yourself.

| Attribute | Meaning |
|---|---|
| `run_id` | The run's ID. |
| `mode` | `"live"`, `"replay"` or `"resume"`. |

#### `run.llm`

```python
async def llm(self, model: Model, messages: list[dict[str, Any]], *, output: type | None = None, **options: Any) -> Handle
```

Calls a model. `messages` is a list built with `jl.user`, `jl.assistant` and `jl.system`; contents may contain handles, which are resolved for the request without revealing them to your code. `**options` (for example `max_tokens`, `temperature`) go into the request and may also contain handles.

Returns a handle to the model result: a dict with `text`, `stop_reason`, `model`, `usage`, `raw`, and for the bundled adapters `content` and `tool_calls`. With `output=SomePydanticModel`, the request asks for structured output and the handle points at the validated object (`result["parsed"]`).

The result's label combines the run's context label and the labels of every handle in the request: the model's output is as untrusted as anything it read.

**Raises** `BudgetExceeded`, `NoPrice`, `ContextTooLarge`, `OversizedInput`, `DeadlineExceeded` (refused before sending), `EffectFailed` (the adapter raised, or structured output didn't validate).

```python
reply = await run.llm(model, [jl.system("Be brief."), jl.user(ticket.body)], max_tokens=500)
text = run.reveal(reply.text)
```

#### `run.extract`

```python
async def extract(self, model: Model, text: str | Handle, schema: type | dict[str, Any], **options: Any) -> Handle
```

Quarantined extraction (W6): calls a model with **no tools** and the untrusted `text` wrapped in `<untrusted>`, asks for JSON matching `schema` (a JSON Schema dict or a Pydantic model class), and validates the reply. Returns a handle to the validated object. Constrained fields (booleans, numbers with both a minimum and maximum, enums/consts, and strings with a whole-string `pattern`) get `integrity="untrusted_typed"`; free-text fields stay `"untrusted"`. Readers and tags from the input travel with every field, and the whole object is `untrusted_typed` only when every declared field is typed.

The model request never includes tools or tool choices, even if passed in `**options`. Invalid model output fails the call with `EffectFailed` (and is recorded as failed, not returned). The gateway counterpart journals metadata only, never the input text. Replay reuses the recorded labels.

```python
product = await run.extract(model, page, Product)          # Pydantic model, or a JSON Schema dict
sku = product.field("sku")                                 # label: untrusted_typed
await run.call(add_to_cart, sku=sku)                       # policy opts in below
```

Enable typed fields with `requires_trusted(..., allow_untrusted_typed=True)`; raw `untrusted` is still refused.

```python
policy = jl.Policy([jl.requires_trusted("add_to_cart", args=["sku"], allow_untrusted_typed=True)])
```

**Raises** `EffectFailed` (model error or invalid output), `BudgetExceeded`, `NoPrice`, `ContextTooLarge`, `OversizedInput`, `DeadlineExceeded`, `TypeError` (bad `text` or schema argument).

#### `run.call`

```python
async def call(self, tool_or_cap: Tool | Capability, /, **kwargs: Any) -> Handle
```

Calls a tool through a capability. Passing a `Tool` grants it implicitly (once per run). Arguments must be keywords. An argument that is an unmodified handle keeps its own label; any other value, including a dict or list that contains handles, gets the run's context label joined with the labels of the handles inside it.

Returns a handle to the tool's result, labelled with the tool's `output` declaration, lowered to untrusted if the call or its arguments were untrusted (unless the tool declares `independent_of_args=True`).

**Raises** `CapabilityError`, `ManifestChanged`, `PolicyViolation`, `ApprovalRequired`, `ApprovalDenied`, `ApprovalExpired`, `BudgetExceeded`, `DeadlineExceeded`, `EffectFailed`, `TypeError` (not a tool or capability).

```python
order = await run.call(lookup_order, order_id="1042")
await run.call(issue_refund, order_id=order.order_id, amount=order.total)
```

#### `run.agent`

```python
async def agent(self, model: Model, prompt: str | Handle | list[dict[str, Any]], *,
                tools: list[Tool | Capability] = (), max_steps: int = 10,
                system: str | None = None, **options: Any) -> Handle
```

A tool-using loop: the model is called with tool definitions (name, docstring, JSON Schema from the signature) and its tool calls are executed until it answers without calling a tool.

- Every call the model proposes goes through the kernel like any other, and carries the label of the model's output (everything the model has read).
- A tool name the model invents gets the result `"Refused: that tool isn't available."`.
- A refused call is reported to the model with fixed text from `Refused.model_message`, never with the arguments.
- A failing tool is reported as `"The tool failed (<ErrorType>)."`, without its message.
- Tool names are sanitised to `[a-zA-Z0-9_-]`, at most 64 characters.

Returns a handle to the final model result. **Raises** `StepLimit` after `max_steps` model calls, plus any refusal of the model call itself.

```python
answer = await run.agent(claude, "How do I rotate a key?", tools=[search_docs], max_steps=8)
return run.reveal(answer.text)
```

#### `run.grant`

```python
def grant(self, tool_: Tool) -> Capability
```

Returns a capability for a tool. Only tools allowed by `jl.start(grants=...)` can be granted, and only by the top-level run. If the tool has a manifest (MCP tools), the manifest's digest is pinned. **Raises** `CapabilityError` if the tool isn't among the run's grants, or if called from a sub-run.

#### `run.reveal`

```python
def reveal(self, handle: Handle) -> Any
```

Returns the handle's value as plain data. The run's context label rises to include the value's label, and from then on every call the run makes carries it, because your code may have been steered by what it read. The rise is journaled as a `reveal` entry (only when the label actually changes). It never goes down.

**Raises** `TypeError` if the argument isn't a handle, `HandleMisuse` if it belongs to another run.

#### `run.endorse`

```python
async def endorse(self, handle: Handle, *, reason: str,
                  check: Tool | Capability | None = None, **check_args: Any) -> Handle
```

Returns a new handle to the same value, labelled trusted. Readers and tags are kept. Journaled as a `relabel` entry with `reason`.

- With `check`, the check tool is called with `check_args` (which may include the handle). Its result must be exactly `True` and labelled trusted, so declare it `output=jl.trusted(independent_of_args=True)`.
- Without `check`, your code vouches for the value.

Only the value the handle points at is endorsed, never its siblings. **Raises** `EndorsementFailed` if the check's result isn't trusted or isn't `True`, `TypeError` if the check returns a field rather than a plain verdict, plus any refusal of the check call.

```python
order_id = await run.endorse(triage.order_id, check=order_belongs_to,
                             order_id=triage.order_id, customer_id=customer_id,
                             reason="order belongs to the logged-in customer")
```

#### `run.declassify`

```python
def declassify(self, handle: Handle, *, to: dict[str, Any] = readers.public, reason: str) -> Handle
```

Returns a new handle to the same value with readers set to `to` and all tags removed. Integrity is unchanged. Journaled as a `relabel` entry.

#### `run.context_label`

Property. The run's context label: a dict with `integrity`, `readers`, `tags` and `sources`. Starts trusted and public; rises with every `reveal`.

#### `run.now`, `run.random`, `run.uuid`

```python
def now(self) -> float      # seconds since the epoch
def random(self) -> float   # in [0, 1)
def uuid(self) -> str       # a UUID4 string
```

Recorded, so a replay sees the same value. Synchronous. They are journaled as `host` effects, labelled trusted, and don't count as steps. Use them instead of `time.time()`, `random` and `uuid.uuid4()`, which make replay diverge.

#### `run.gather`

```python
async def gather(self, *aws: Awaitable[T]) -> list[T]
```

Runs awaitables concurrently. Each gets its own task path by position (`root/0/0`, `root/0/1`, ...), so replay matches results correctly whatever order they finish in. Use it instead of `asyncio.gather`.

```python
a, b = await run.gather(run.call(search, q="a"), run.call(search, q="b"))
```

#### `run.remaining`, `run.spent`

Properties. `remaining` is `{"usd", "input_tokens", "output_tokens", "steps", "seconds"}`: what is left for this run or sub-run, after reservations and the limits of every ancestor (`None` means unlimited; `seconds` is the time to the deadline). `spent` is `{"usd", "input_tokens", "output_tokens", "steps"}`.

#### `run.spawn`

```python
def spawn(self, budget: Budget, grants: list[Capability] | None = None) -> SubRun
```

Starts a sub-run whose budget is carved from this run's remaining budget, holding only the capabilities in `grants`. It starts with this run's context label. Its deadline is the earlier of its own and its parent's; per-call caps (`context_tokens`, `max_tool_result_tokens`, `approvals`, `approval_ttl`) default to the parent's. **Raises** `BudgetExceeded` if the slice doesn't fit (journaled), `CapabilityError` if a capability isn't held by this run.

```python
async with run.spawn(jl.Budget(usd=0.25, steps=5), grants=[run.grant(search)]) as child:
    await child.call(search, q="x")
```

### `jl.SubRun`

A `Run` with its own budget slice and capabilities. It has every `Run` method. A sub-run can't call `grant` (pass capabilities with `spawn(grants=...)`); calling a `Tool` directly in a sub-run therefore raises `CapabilityError` unless a capability for it was passed in.

| Member | Meaning |
|---|---|
| `end()` | Ends the sub-run; unused budget returns to the parent. Returns what it spent. Calling it twice is harmless. |
| `async with` / `with` | Calls `end()` on exit. Sub-runs still open when the run ends are ended automatically. |

### `jl.user`, `jl.assistant`, `jl.system`

```python
def user(content: Any) -> dict[str, Any]       # {"role": "user", "content": content}
def assistant(content: Any) -> dict[str, Any]  # {"role": "assistant", "content": content}
def system(content: Any) -> dict[str, Any]     # {"role": "system", "content": content}
```

Message builders for `run.llm`. `content` may be a string, a handle or a list of content blocks. The Anthropic adapter turns leading `system` messages into the top-level `system` parameter.

---

### `jl.strict`

```python
with jl.strict():          # mode="refuse" by default
    ...
with jl.strict("warn"):
    ...
```

A best-effort runtime guard against unmediated network and subprocess calls
from Python host code. While active, `socket.socket.connect`/`connect_ex`/
`sendto`/`sendmsg` for IPv4/IPv6, DNS lookups (`getaddrinfo`, `gethostbyname*`,
`gethostbyaddr`), `subprocess.Popen` (and so `subprocess.run` and friends),
the `os` and `posix` process primitives (`system`, `popen`, `fork`, `forkpty`,
`spawn*`, `exec*`, `posix_spawn*`, `startfile`) and the low-level launchers used by `multiprocessing`
(`_posixsubprocess.fork_exec` on POSIX, `_winapi.CreateProcess` on Windows) are
patched: outside a Jackline-mediated effect (a tool call, model adapter,
approver or reconciler) they raise `jl.UnmediatedCall` in `"refuse"` mode or
emit `jl.UnmediatedCallWarning` in `"warn"` mode. Connections, DNS lookups,
UDP sends and subprocesses/multiprocessing process launches inside a mediated
tool or model adapter are allowed (asyncio executor calls copy the context).
Nested contexts work (refuse wins); the patched methods are restored when the
outermost context exits.

It cannot see native/extension code, already-open sockets or handles,
background threads that don't inherit the context, or process functions bound
with `from os import ...` before strict mode starts. Use it as a warning rail
alongside `jackline check` and a sandbox, not as the only control.

### `jl.telemetry`

Local OpenInference-shaped tracing. Tracing is off unless configured:

```python
jl.telemetry.configure("traces.jsonl")      # or set JACKLINE_TRACE_FILE
jl.telemetry.configure(otlp_endpoint="http://127.0.0.1:6006", otlp_headers={"x-project-name": "app"})
with jl.telemetry.span("retrieve", kind="RETRIEVER", input={"q": "x"}) as span:
    span.output = {"docs": []}
jl.telemetry.disable()
```

A run records an `AGENT` root span, nested `LLM`/`TOOL` spans for effects, and
your custom spans. Spans include `input.value`/`output.value`/mime-type
attributes; LLM spans include `llm.system`, `llm.model_name` and
`llm.token_count.*`. `otlp_endpoint=` or `JACKLINE_TRACE_OTLP_ENDPOINT` exports
OTLP/HTTP protobuf as well; `flush()` waits for queued exports.
Explicit `configure()` captures inputs/outputs by default; tracing enabled only
through `JACKLINE_TRACE_FILE` or the OTLP env vars is metadata-only unless
`JACKLINE_TRACE_PAYLOADS=1` is set. `JACKLINE_TRACE_PAYLOADS=0` or
`capture_payloads=False` omits inputs/outputs. Trace files are created
owner-only (`0600`). `recent()` returns the in-memory spans; `reset()` clears state.

### `jl.evals`

Replay-backed evaluation helpers:

```python
name, cases = jl.evals.load_cases("cases.json")
report = jl.evals.run_eval(cases, journal="runs.db", agent=None, judge=None)
diff = jl.evals.compare_reports(baseline, report)
```

`run_eval` checks case expectations (status, refusals, tools, effects, result
text, cost), optionally replays through `jl.replay` with `agent=`, and supports
custom judges. See [Evals and regression runs](../guides/evals.md).

### `jl.annotations`

Local quality feedback records (separate from safety approvals):

```python
jl.annotations.add("runs.db.annotations.jsonl", target="run", target_id="r1", label="good", note="...")
rows = jl.annotations.all(path, run_id="r1", label="good")
```

`target` is `"run"` or `"span"`; filters include `run_id`, `span_id`,
`trace_id` and `label`. The same store backs the devtools annotations UI and
`jackline annotate`.

### `jl.annotations` workflow fields

`jl.annotations.add(..., assignee="alice")` creates an `open` annotation.
`jl.annotations.update(path, annotation_id, status="resolved", assignee="bob", note=..., actor="carol")`
appends a workflow update; `jl.annotations.all(..., status=..., assignee=...)`
materializes latest state and filters. Status values are `open`, `in_progress`
and `resolved`. `jl.annotations.bulk_update(path, [id1, id2], status="resolved", assignee="dana", actor="carol")`
applies one workflow update to several annotations atomically, and
`jl.annotations.comment(path, annotation_id, "Missing refund total", author="sme")`
appends a threaded review comment; materialized annotations expose `comments`
in creation order. `jl.annotations.adjudicate(path, annotation_id, "good", note=..., author="lead")`
records a reviewer adjudication (`adjudicated_label`/`adjudication_note`/
`adjudicated_by`/`adjudicated_at_ms`) without changing the original label, and
`jl.annotations.agreement(path)` computes pairwise percent agreement and Cohen's
kappa across binary SME labels (`jackline-annotation-agreement/1`). The DevTools
API adds `POST /api/annotations/{id}/comment`, `POST /api/annotations/{id}/adjudicate`
and `GET /api/annotations/agreement`.

### `jl.evals.save_dataset` / `load_dataset` / `split_dataset`

```python
saved = jl.evals.save_dataset("cases.json", cases, name="support", version="2026-12")
dataset = jl.evals.load_dataset("cases.json")   # verifies content_sha256
split = jl.evals.split_dataset(cases, holdout=0.2, seed="golden")
digest = jl.evals.dataset_digest(cases)
```

Writes/reads `jackline-eval-dataset/1` JSON with content-hash versioning and
optional metadata; `load_dataset` rejects tampered hashes. `split_dataset`
returns deterministic golden/holdout case lists with no overlap. CLI eval
reports include the loaded dataset metadata under `dataset`. See
[Dataset and experiment versioning](../guides/evals.md#dataset-and-experiment-versioning).

### `jl.evals.llm_judge`

```python
judge = jl.evals.llm_judge(cheap_model, "Pass when the answer is accurate.")
report = jl.evals.run_eval(cases, journal="runs.db", judge=judge)
```

Runs one budgeted LLM call per case through `jl.start` (default hard budget
$0.25 / 2 minutes / 2 steps), sends case metadata plus actual status/tools/
value/cost (not journal entries), and parses JSON or plain PASS/FAIL verdicts.
Configure `budget=` or `journal=` as needed.

### `jl.evals.cases_from_annotations`

```python
dataset = jl.evals.cases_from_annotations(
    "runs.db.annotations.jsonl", journal="runs.db", label="good"
)
Path("cases.json").write_text(json.dumps(dataset, indent=2))
```

Promotes positive or explicitly `expect:*`-tagged annotations into eval cases;
returns `{name, cases, promoted, skipped}`. Negative/unclear annotations are
skipped unless they carry an explicit expectation tag.

### `jl.online_evals`

```python
rules = jl.online_evals.load_rules("online-rules.json")
results = jl.online_evals.run_once(
    rules, journal="runs.db", out="online.jsonl",
    judge=jl.evals.llm_judge(cheap_model, "Pass when accurate."),
    alert_url="https://hooks.example.test/quality", alert_secret="...",
)
```

Watches finished runs in a journal, applies deterministic `sample_rate` and
`when` filters, evaluates `expect` checks (and optional budgeted judge), appends
`jackline.online_eval/1` JSONL records idempotently to `out`, and optionally
posts signed `quality_eval_failed` / rolling-window `quality_regression` alerts.
Pass `run_ids=` to limit a pass. See
[Online eval guardrails](../guides/evals.md#online-eval-guardrails).

### `jl.evals.calibrate_judge`

```python
calibration = jl.evals.calibrate_judge(report, "runs.db.annotations.jsonl")
```

Compares judge-check verdicts in an eval report with SME positive/negative
annotations and returns confusion counts, accuracy, precision, recall, F1,
Cohen's kappa and disagreement details (`jackline-judge-calibration/1`).
Override label vocabularies with `positive_labels=` / `negative_labels=`.
CLI: `jackline eval ... --calibrate ANNOTATIONS.jsonl`. See
[Judge calibration](../guides/evals.md#judge-calibration-against-sme-labels).

### `jl.incident`

```python
report = jl.incident.run(
    "RUN-ID", journal="runs.db", annotations_path="runs.db.annotations.jsonl",
    label="good", note="fixed in v2", author="alice", tags=["regression"],
    promote="incidents/cases.json", policy_path="candidate.json",
)
print(jl.incident.render_text(report))
```

Runs the incident review loop: postmortem, optional annotation, per-run
annotation promotion to a versioned eval dataset and optional candidate-policy
simulation (`jackline-incident-loop/1`). Does not execute the agent or call a
model. CLI: `jackline incident RUN ...`. See
[Incident review loop](../guides/stages.md#from-incident-to-regression-and-policy-check).

### `jl.evals.compare_variants` / `rollout_gate`

```python
comparison = jl.evals.compare_variants(control, {"v2": candidate, "v3": other})
gate = jl.evals.rollout_gate(
    control, candidate, max_regressions=0, min_pass_rate_delta=0.0,
    min_cases=1, label="v2",
)
```

Aligns eval reports by case id and reports pass-rate deltas, improved/regressed
cases, missing/extra cases and a per-case matrix
(`jackline-variant-comparison/1`). `rollout_gate` adds coverage, regression-budget
and pass-rate-delta checks (`jackline-rollout-gate/1`, `ok` boolean). CLI:
`jackline rollout-gate CONTROL.json CANDIDATE.json [--max-regressions N]
[--min-delta F] [--min-cases N] [--out REPORT.json]`. See
[A/B variant comparison and rollout gates](../guides/evals.md#ab-variant-comparison-and-rollout-gates).

### `jl.integrations`

Optional dependency-free instrumentation helpers:

```python
jl.integrations.instrument_client(openai_client)       # auto-detect
jl.integrations.instrument_anthropic(anthropic_client) # messages.create
jl.integrations.instrument_mcp(session)                # call_tool -> TOOL span
jl.integrations.instrument_vector_store(store)         # search -> RETRIEVER span
handler = jl.integrations.langchain_handler()          # callbacks=[handler]
@jl.integrations.traced("step", kind="CHAIN")
```

All helpers record OpenInference spans into the active trace/OTLP pipeline and
delegate to the original client call unchanged. They observe calls only; use
Jackline model adapters/tools for policy, budget and journal enforcement.

### `jl.sandbox`

```python
info = jl.sandbox.init("agent-sandbox", repo="~/src/my-repo", allow_hosts=["pypi.org", "github.com"])
jl.sandbox.up("agent-sandbox")          # docker compose up -d
jl.sandbox.down("agent-sandbox")        # docker compose down
```

Generates and runs a hardened two-network Docker sandbox (read-only root,
dropped capabilities, no-new-privileges, resource limits, only the repo
mounted). `init` raises `ValueError` for dangerous mounts (`/`, home or an
ancestor of home) and `FileExistsError` unless `force=True`. See
[Hardened sandbox](../guides/sandbox.md).

### `jl.postmortem`

```python
report = jl.postmortem.report(
    "RUN-ID", journal="runs.db", traces="traces.jsonl",
    annotations="runs.db.annotations.jsonl", baseline="good-run",
)
print(jl.postmortem.render_text(report))
```

Builds a postmortem from recorded journal entries, traces, annotations and an
optional baseline comparison without executing the agent. Returns `status`,
`spent`, `counts`, `timeline`, `traces`, `annotations`, `findings`,
`suggestions` and `baseline` fields. See
[One line across dev/prod/postmortem](../guides/stages.md).

### `jl.playground`

Re-run a recorded run with edited prompt/model under budget:

```python
report = await jl.playground.run_async(
    agent, "r1", journal="runs.db", prompt="new prompt", model=cheap_model,
    out_journal="playground.db",
)
jl.playground.save_case("cases.json", report)
```

`run` is the synchronous wrapper. The new run keeps the recorded input args,
policy and grants; the default budget is $1 / 2 minutes. See
[Prompt playground](../guides/playground.md).

### `jl.gateway_config`

```python
cfg = jl.gateway_config.load("jackline.toml", policy=None, scope="agents/task:1")
cfg.policy    # jl.Policy mapped from requires_trusted rules
cfg.budget    # jl.Budget from tightest matching [[budget]] rule
cfg.grants    # allow_tools list when deny_unlisted is enabled, else None
cfg.warnings  # gateway-only rules not enforced locally
```

Loads the native gateway TOML for local library runs and policy experiments.
`jl.Policy.load("jackline.toml")` uses the same loader.

## Values and labels

### `jl.Handle`

A value from the outside world, held by the kernel with its label. Returned by `run.llm`, `run.call`, `run.agent`, `run.endorse` and `run.declassify`.

| Member | Meaning |
|---|---|
| `handle.field(key)`, `handle[key]`, `handle.name` | A handle to a part of the value (`key` is a `str` or `int`). Doesn't reveal anything. Attribute access works for names not starting with `_`, except `field` and `label`, which are methods of the handle: use `handle["label"]` for a field with that name. |
| `handle.label` | The label of the value, or of the top-level field the handle points into: `{"integrity", "readers", "tags", "sources"}`. Reading a label doesn't change the context. |
| `run.reveal(handle)` | The only way to read the value. |

Labels are kept per top-level field. A handle to the whole value carries the combination of every field's label.

`str()`, `bool()`, `format()`, `len()`, `iter()`, `int()` and `float()` raise `HandleMisuse`, so a handle can't be read by accident. A handle can only be used in the run that produced it.

```python
email = await run.call(read_email, id=7)
summary = await run.llm(model, [jl.user(email.body)])   # passed along unrevealed
print(email.body.label["integrity"])                     # "untrusted"
```

### Label dicts

A label, as returned by `handle.label` and `run.context_label`:

| Key | Values |
|---|---|
| `integrity` | `"trusted"`, `"untrusted_typed"` or `"untrusted"`. `untrusted_typed` is a constrained field returned by `run.extract`; `requires_trusted` refuses it unless the policy sets `allow_untrusted_typed=True`. |
| `readers` | `{"kind": "public"}` or `{"kind": "only", "principals": [...]}`; an empty list means private. |
| `tags` | Sorted list of strings, for example `["secret:payroll"]`. |
| `sources` | Which effects the value came from, like `"read_email@root#1"`. At most 8 are kept. |

Combining two labels takes the lower integrity, the readers allowed by both, all tags and all sources.

### `jl.trusted`

```python
def trusted(readers: dict[str, Any] = readers.public, tags: Iterable[str] = (),
            independent_of_args: bool = False) -> LabelSpec
```

Output the agent may act on: from your own systems, or a verifier. A result is never more trusted than the call that produced it: if the tool is called in an untrusted context or with untrusted arguments, its result is untrusted. Set `independent_of_args=True` only for tools whose answer is reliable whatever input they get, such as a check that an order belongs to a customer.

### `jl.untrusted`

```python
def untrusted(readers: dict[str, Any] = readers.private, tags: Iterable[str] = ()) -> LabelSpec
```

Output from the outside world. The default for every tool.

### `jl.fields`

```python
def fields(default: LabelSpec | None = None, **per_field: LabelSpec) -> LabelSpec
```

Different labels for different top-level fields of a dict result. Fields not named get `default` (default: `jl.untrusted()`). `independent_of_args` is taken from `default`.

```python
@jl.tool(effect="read_only", output=jl.fields(customer_id=jl.trusted(), body=jl.untrusted()))
def get_ticket(id: int) -> dict: ...
```

### `jl.document` / `jl.source_tag` / `jl.block_source`

```python
@jl.tool(effect="read_only", output=jl.document("wiki.internal", trust="trusted", tags=["rag"]))
def read_wiki(query: str) -> str: ...

jl.Policy([jl.block_source("public-web", into=["send_email.*"])])
jl.source_tag("wiki.internal")  # "source:wiki.internal"
```

`document(...)` labels retrieved content with a `source:<name>` provenance tag
and trusted/untrusted integrity; `block_source(...)` builds a `no_flow` rule
for that source tag pattern. See
[Safe RAG context](../guides/rag-context.md).

### `jl.LabelSpec`

```python
@dataclass(frozen=True)
class LabelSpec:
    base: dict[str, Any]
    fields: dict[str, dict[str, Any]] = {}
    independent_of_args: bool = False
    def to_kernel(self) -> dict[str, Any]
```

What a tool declares about its output. Build it with `trusted`, `untrusted` and `fields` rather than directly. It is trusted configuration: a wrong declaration voids the data-flow guarantee for that tool.

### `jl.readers`

Who may receive a value.

| Member | Value |
|---|---|
| `jl.readers.public` | `{"kind": "public"}` |
| `jl.readers.private` | `{"kind": "only", "principals": []}` |
| `jl.readers.only(*principals)` | `{"kind": "only", "principals": sorted(set(principals))}` |

---

## Tools and capabilities

### `jl.tool`

```python
def tool(fn: Callable[..., Any] | None = None, *, name: str | None = None,
         effect: Literal["read_only", "idempotent", "irreversible"] = "irreversible",
         cost: float = 0.0, output: LabelSpec | None = None,
         reconcile: Callable[..., Any] | None = None)
```

Declares a function (sync or async) as a tool. Use it bare (`@jl.tool`) or with options. Returns a [`Tool`](#jltool_1).

| Parameter | Meaning |
|---|---|
| `name` | The tool's name, used in policies, grants and the journal. Default: the function's name. |
| `effect` | What resume does if the call was cut off by a crash: `read_only` (run again), `idempotent` (run again with the same idempotency key), `irreversible` (never re-run automatically; the default). |
| `cost` | Dollars per call, counted against the money budget. |
| `output` | The result's label. Default: `jl.untrusted()`. |
| `reconcile` | For irreversible tools: `reconcile(args: dict, idempotency_key: str)`, sync or async, returning `jl.committed(value)`, `jl.not_committed()` or `jl.unknown()`. Called by `jl.resume` for a call cut off by a crash. |

A parameter annotated `jl.EffectContext` receives the call's context and is not shown to models. The docstring is the description models see. Return values must be plain data, pydantic models or dataclasses; anything else makes the call fail with `EffectFailed` (`TypeError`).

**Raises** `ValueError` for an unknown `effect`.

```python
@jl.tool(effect="idempotent", cost=0.01)
async def close_ticket(ticket_id: str, ctx: jl.EffectContext) -> dict:
    """Close a support ticket."""
    return await helpdesk.close(ticket_id, idempotency_key=ctx.idempotency_key)
```

### `jl.Tool`

```python
@dataclass
class Tool:
    fn: Callable[..., Any]
    name: str
    description: str
    effect: Literal["read_only", "idempotent", "irreversible"]
    ctx_param: str | None
    cost_usd: float = 0.0
    output: LabelSpec | None = None
    manifest: Callable[[], dict[str, Any]] | None = None
    reconcile: Callable[..., Any] | None = None
    def input_schema(self) -> dict[str, Any]
```

What `@jl.tool` returns. `input_schema()` gives the JSON Schema shown to models: from the manifest for MCP tools, otherwise from the function signature (through pydantic if installed, or a minimal schema without it). Calling the tool object directly is not supported; call it with `run.call`.

### `jl.EffectContext`

```python
@dataclass(frozen=True)
class EffectContext:
    identity: str          # the call's identity, e.g. "root#3"
    idempotency_key: str   # 32 hex characters, derived from the run ID and the call identity
    effect_id: int
```

Passed to a tool that declares a parameter annotated with it. The idempotency key is the same every time the same logical call runs, including after a crash, so pass it to APIs that support idempotency keys.

### `jl.Capability`

Permission to call one tool, possibly narrowed. Get one with `run.grant(tool)`.

| Member | Meaning |
|---|---|
| `id` | The capability's number in the run. |
| `tool` | The `Tool` it is for. |
| `narrow(*, max_calls=None, args=None, expires=None)` | A narrower capability (see below). |
| `requiring_approval()` | The same capability, but every call through it asks a human first. |

```python
def narrow(self, *, max_calls: int | None = None,
           args: dict[str, dict[str, Any] | list[dict[str, Any]]] | None = None,
           expires: float | None = None) -> Capability
```

`max_calls` limits the number of calls through this capability. `args` maps argument names to one constraint or a list of constraints. `expires` is in seconds from now. The new capability is checked together with all its ancestors, so narrowing can only remove permissions. The narrowing is journaled as a `grant_issued` entry with its parent. **Raises** `CapabilityError` if this run doesn't hold the capability.

```python
cap = run.grant(issue_refund).narrow(max_calls=1, args={"amount": jl.at_most(200)}, expires=60)
await run.call(cap, order_id="1042", amount=30.0)
await run.call(cap.requiring_approval(), order_id="1043", amount=50.0)
```

### Constraint helpers

| Helper | Signature | Passes when the argument... |
|---|---|---|
| `jl.at_most` | `at_most(value: float)` | is a number `<= value`. |
| `jl.at_least` | `at_least(value: float)` | is a number `>= value`. |
| `jl.one_of` | `one_of(values: Iterable[Any])` | equals one of `values`. |
| `jl.equals` | `equals(value: Any)` | equals `value`. |
| `jl.prefix` | `prefix(value: str)` | is a string starting with `value`. |

A missing argument is checked as `null`, so it fails every constraint except `equals(None)` and `one_of([..., None])`. A string never passes `at_most` or `at_least`, even if it looks like a number. A failed constraint raises `CapabilityError` naming the argument and the rule.

---

## Policy

### `jl.Policy`

```python
@dataclass
class Policy:
    rules: list[dict[str, Any]] = []
    def to_dict(self) -> dict[str, Any]
    def export(self, path: str | Path) -> None
    @classmethod
    def load(cls, path: str | Path) -> Policy
```

A list of rules, checked by the kernel on every tool call. Every rule is evaluated and the strictest outcome wins: refuse, then ask for approval, then allow.

- `export(path)` writes the policy for review: YAML (through PyYAML) for `.yaml`/`.yml` when PyYAML is installed, JSON otherwise.
- `load(path)` reads it back (JSON, YAML with PyYAML, or a gateway `jackline.toml` via `jl.gateway_config.load`). `Policy.load(p) == policy` for an exported policy.
- Rules are validated when the run starts: an unknown rule name or option raises `ValueError`.

### Rule builders

| Builder | Signature |
|---|---|
| `jl.requires_trusted` | `requires_trusted(*tools: str, args: list[str] \| None = None, otherwise: Literal["refuse", "approve"] = "refuse", allow_untrusted_typed: bool = False) -> dict` |
| `jl.no_flow` | `no_flow(tags: str, into: list[str], destination: str \| None = None) -> dict` |
| `jl.approve_if_untrusted` | `approve_if_untrusted(*tools: str) -> dict` |

Exact semantics, edge cases and the refusals each produces are in the [policy rules reference](policy-rules.md).

```python
policy = jl.Policy([
    jl.requires_trusted("issue_refund", otherwise="approve"),
    jl.requires_trusted("issue_refund", args=["amount", "order_id"]),
    jl.requires_trusted("add_to_cart", args=["sku"], allow_untrusted_typed=True),
    jl.no_flow("secret:*", into=["send_email.body"], destination="to"),
    jl.approve_if_untrusted("send_*"),
])
policy.export("policy.yaml")
```

---

## Approvals and receipts

### Approvers

An approver is any callable `approver(request: ApprovalRequest) -> Decision`, sync or async. It is called when a policy rule or `cap.requiring_approval()` wants a human. It must return `jl.approve(...)`, `jl.deny(...)` or `jl.pause()`; anything else fails the run with `TypeError`.

```python
async def approver(req: jl.ApprovalRequest) -> jl.approvals.Decision:
    print(req.summary)
    return jl.approve(by="alice") if await ask_slack(req.summary) else jl.deny("not today", by="alice")
```

### `jl.ApprovalRequest`

```python
@dataclass(frozen=True)
class ApprovalRequest:
    id: str
    tool: str
    args: dict[str, Any]
    summary: str
    arg_labels: dict[str, Any] = {}
    call_label: dict[str, Any] = {}
    findings: list[dict[str, Any]] = []
    digest: str = ""
    expires_at: float = 0.0
```

| Field | Meaning |
|---|---|
| `id` | The approval ID. It is the call's identity, for example `"root#5"`. Use it as the key in `jl.resume(approvals=...)`. |
| `tool`, `args` | The exact call. |
| `summary` | Text written by the kernel from the real call and its labels, never by the model. |
| `arg_labels` | Each argument's label. |
| `call_label` | The context label the call was decided in. |
| `findings` | Why a human is asked: one dict per rule, with `rule`, `rule_index` and `why`. |
| `digest` | Binds the decision to these exact arguments, argument labels and call label. |
| `expires_at` | Unix time in seconds. A decision made later is treated as expired. |

A summary looks like this (from a real run):

```text
Call `issue_refund` with:
  amount = 42.0    [trusted, public, from lookup_order@root#0]
  order_id = "1042"    [trusted, public, from lookup_order@root#0]
Decided in context: [untrusted, private, from lookup_order@root#0, mock:mock@root#2, read_email@root#1]
Why a human is asked:
  - requires_trusted(issue_refund, otherwise=approve): the decision to call `issue_refund` was made in an untrusted context (untrusted, private, from lookup_order@root#0, mock:mock@root#2, read_email@root#1)
```

### Decisions

| Function | Signature | Effect |
|---|---|---|
| `jl.approve` | `approve(by: str = "", reason: str = "") -> Decision` | Allow this one call. Single use. |
| `jl.deny` | `deny(reason: str = "", by: str = "") -> Decision` | Refuse; the agent gets `ApprovalDenied`. Note the argument order: `reason` first. |
| `jl.pause` | `pause() -> Decision` | Return from an approver to pause the run: `jl.start` returns `status="paused"` with the request in `result.pending`. |

`Decision` is `jackline.approvals.Decision(kind: Literal["approve", "deny", "pause"], by: str = "", reason: str = "")`.

### The `jl.approvals` module

| Name | Signature | Meaning |
|---|---|---|
| `approvals.pause` | `pause() -> Approver` | An approver that always pauses. Pass it as `approver=jl.approvals.pause()`. |
| `approvals.always` | `always(decision: Decision) -> Approver` | An approver that always gives the same answer. For tests. |
| `approvals.Decision`, `approvals.Receipt` | | The decision and receipt types. |
| `approvals.approve`, `deny`, `committed`, `not_committed`, `unknown`, `ApprovalRequest` | | Same objects as the top-level names. |

!!! warning "`jl.pause` and `jl.approvals.pause` are different"
    `jl.pause()` returns a **decision**, for use inside your own approver. `jl.approvals.pause()` returns an **approver**, for `approver=`. Passing `approver=jl.pause()` fails the first time an approval is needed.

Approvals are counted against `Budget(approvals=...)` when requested, and expire after `Budget(approval_ttl=...)` seconds (default 24 hours). In replay, a run that paused replays to `paused` without asking anyone.

### Receipts for in-doubt calls

Returned by a tool's `reconcile` function.

| Function | Signature | Meaning |
|---|---|---|
| `jl.committed` | `committed(value: Any = None) -> Receipt` | The call happened; `value` is used as its result. |
| `jl.not_committed` | `not_committed() -> Receipt` | It didn't happen; it may run again, with the same idempotency key. |
| `jl.unknown` | `unknown() -> Receipt` | Can't tell; the run stops with `status="in_doubt"`. Returning `None` means the same. |

```python
def check_payment(args: dict, idempotency_key: str):
    receipt = bank.find(idempotency_key)
    return jl.committed(receipt) if receipt else jl.not_committed()

@jl.tool(reconcile=check_payment)
def pay(invoice: int, amount: float, ctx: jl.EffectContext) -> dict:
    return bank.pay(invoice, amount, idempotency_key=ctx.idempotency_key)
```

---

## Budgets

### `jl.Budget`

```python
@dataclass(frozen=True)
class Budget:
    usd: float | None = None
    input_tokens: int | None = None
    output_tokens: int | None = None
    steps: int | None = None
    minutes: float | None = None
    seconds: float | None = None
    context_tokens: int | None = None
    max_tool_result_tokens: int | None = None
    approvals: int | None = None
    approval_ttl: float | None = None
```

Hard limits for a run or sub-run. Every field is optional; `None` means unlimited.

| Field | Limit |
|---|---|
| `usd` | Money, in dollars. Needs a price for every model used (built in, or `prices=`), or LLM calls are refused with `NoPrice`. |
| `input_tokens`, `output_tokens` | Totals across all LLM calls. |
| `steps` | Number of LLM and tool calls. `now`/`random`/`uuid` and refused calls don't count. |
| `minutes`, `seconds` | Wall-clock deadline from the start (they add up). Calls are refused after it, and a call still running at the deadline is cancelled with `DeadlineExceeded`. `0` means no deadline. |
| `context_tokens` | The most input any single LLM call may have (`ContextTooLarge`). |
| `max_tool_result_tokens` | Tool results larger than this (estimated at one token per three bytes of JSON) are kept out of model context: passing one to `run.llm` raises `OversizedInput`. |
| `approvals` | How many times the run may ask a human. |
| `approval_ttl` | Seconds an approval request stays valid. Default 24 hours. |

Before every LLM or tool call the kernel reserves its worst-case cost and refuses the call if that doesn't fit; after the call it charges the actual cost and releases the rest. The worst case for an LLM call is its estimated input tokens, all priced at the cache-write rate, plus `max_tokens` of output. See [concepts/budgets.md](../concepts/budgets.md).

`Budget` itself doesn't validate its fields; `jl.start` raises `ValueError` for negative values.

```python
result = await jl.start(agent, budget=jl.Budget(usd=2.00, minutes=5, steps=50, approvals=3))
```

---

## Models

### `jl.Model`

Base class for model adapters. Subclass it to support another provider.

| Member | Default | Meaning |
|---|---|---|
| `target` | `"model"` | Name in the journal, e.g. `"anthropic:claude-opus-5-5"`. |
| `mocked` | `False` | Marks journal entries as mocked. |
| `price_key` | `None` | Price-table key. `None` means the call costs no money. |
| `default_max_tokens` | `4096` | Output bound when the request has no `max_tokens`. |
| `request(messages, options) -> dict` | `{"messages": messages, **options}` | Builds the plain data that is recorded and hashed. Must be deterministic. |
| `async cost_request(request) -> dict` | | Worst case: `{"model", "input_tokens", "output_tokens", "fallback"}`. The default input bound is one token per byte of the messages' JSON plus framing. |
| `async execute(request) -> dict` | raises `NotImplementedError` | Sends the request. Return at least `text`, `stop_reason`, `model`, `usage`, `raw`; add `content` and `tool_calls` to support `run.agent`. |
| `usage(result) -> dict \| None` | `result["usage"]` | Actual usage: `input_tokens`, `output_tokens`, optional `cache_write_tokens`, `cache_write_1h_tokens`, `cache_read_tokens`, `served_model`. Without usage, the worst case is charged. |

### `jl.models.Anthropic` and `jl.models.anthropic`

```python
class Anthropic(Model):
    def __init__(self, client: Any, model: str = "claude-opus-5-5", max_tokens: int = 16000,
                 fallbacks: Any = "default", count_tokens: bool = False)

def anthropic(client: Any, model: str = "claude-opus-5-5", **kwargs: Any) -> Anthropic
```

Calls Claude through your own `anthropic.AsyncAnthropic()` client, so credentials, retries and timeouts stay under your control. The `anthropic` package is an optional dependency (`jackline[anthropic]`).

| Parameter | Meaning |
|---|---|
| `client` | An `anthropic.AsyncAnthropic` instance. |
| `model` | Model ID; also the price-table key. |
| `max_tokens` | Default output limit; override per call with `run.llm(..., max_tokens=...)`. |
| `fallbacks` | Server-side refusal fallbacks (`"default"`), used only for `claude-fable-5-2`, `claude-fable-5-1`, `claude-opus-5-5`, `claude-opus-5` and `claude-sonnet-5-5`. With fallbacks on, the reservation uses the higher of the model's price and a $5/$25 per million tokens ceiling, and the actual cost is priced at the model that answered. `None` turns them off. |
| `count_tokens` | Use the API's token-counting endpoint for the input bound (one extra request per call; 35% margin with fallbacks). Default: a safe overestimate, no extra request. |

Leading `system` messages become the `system` parameter; tool results are sent as JSON text. With `output=`, the request uses structured outputs (`output_config`). A reply with `stop_reason == "refusal"` raises `ModelRefused` inside the call, which the agent sees as `EffectFailed` with `error_type == "ModelRefused"`.

```python
import anthropic
claude = jl.models.anthropic(anthropic.AsyncAnthropic(), model="claude-sonnet-5-5")
```

### Built-in prices

Price table version `anthropic-2026-11-03`, in dollars per million tokens (from `crates/jackline-core/src/pricing.rs`). Cache writes cost 1.25 × input; cache reads 0.1 × input unless noted.

| Model IDs | Input | Output | Notes |
|---|---|---|---|
| `claude-fable-5-2`, `claude-mythos-5-2` | 8 | 40 | cache read 0.20 |
| `claude-fable-5-1`, `claude-mythos-5-1`, `claude-fable-5` | 10 | 50 | |
| `claude-opus-5-5` | 4 | 20 | cache read 0.20 |
| `claude-opus-5`, `claude-opus-4-8`, `claude-opus-4-7`, `claude-opus-4-6` | 5 | 25 | |
| `claude-sonnet-5-5` | 2 | 10 | cache read 0.10 |
| `claude-sonnet-5` | 2 | 10 | |
| `claude-sonnet-4-6` | 3 | 15 | |
| `claude-haiku-5-5` | 0.10 | 0.50 | 0.50 / 2.50 above 100,000 input tokens |
| `claude-haiku-4-5` | 1 | 5 | |

Other models need `prices=` when a money budget is set.

### `jl.models.ModelRefused`

`class ModelRefused(Exception)`. Raised by the Anthropic adapter when the model declines (`stop_reason == "refusal"`).

### The `jl.mock` module

Test doubles. Mocked calls pass every check and are journaled like real ones, marked `mocked`.

```python
class MockModel(Model):
    def __init__(self, responses: Iterable[Any], name: str = "mock",
                 price_as: str | None = None, max_tokens: int = 1024)
    calls: list[dict[str, Any]]

def model(responses: Iterable[Any], name: str = "mock", price_as: str | None = None,
          max_tokens: int = 1024) -> MockModel

def tool_call(name: str, text: str = "", **input: Any) -> dict[str, Any]
```

| Name | Meaning |
|---|---|
| `responses` | One per call, in order: a string (the reply text), a dict (the result; may include `usage`, `tool_calls`), or an exception instance to raise. Running out raises `AssertionError` inside the call. |
| `name` | The target is `mock:<name>`. |
| `price_as` | Cost money as if it were this model, to test budgets without an API key. Without `usage` in a response, usage is simulated (about 4 bytes per input token, 4 characters per output token). |
| `max_tokens` | Default output bound. |
| `calls` | Every request received. |
| `tool_call(name, text="", **input)` | A scripted reply in which the model calls one tool. |

```python
model = jl.mock.model([jl.mock.tool_call("search_docs", query="keys"), "Rotate it in settings."],
                      price_as="claude-haiku-5-5")
result = await jl.start(agent, "How?", journal=jl.journal.memory(), budget=jl.Budget(usd=0.01))
```

---

## MCP

The `jl.mcp` module turns tools on an MCP server into Jackline tools. It works with a `ClientSession` from the official `mcp` SDK, or any object with the same `list_tools()` and `call_tool()` methods. It has been tested only against fake sessions so far.

```python
async def connect(session: Any, name: str) -> Server

class Server:
    session: Any
    name: str
    async def refresh(self) -> None
    def tool(self, name: str, *, effect: Literal["read_only", "idempotent", "irreversible"] = "irreversible",
             output: LabelSpec | None = None) -> Tool
    tool_names: list[str]   # property, sorted
```

- `connect` wraps an initialised session and reads its tool list.
- `server.tool(name)` returns a `Tool` named `mcp:<server>/<tool>` (use that name in policies and grants). **Raises** `KeyError` if the server has no such tool.
- Its manifest (name, description, input schema) is pinned when granted. After `refresh()`, if the server changed it (or removed the tool), calls through that capability raise `ManifestChanged` until the tool is granted again.
- Results: `structuredContent` if present, otherwise the joined text content. An MCP error result raises inside the call (`EffectFailed`, `RuntimeError`).
- Output is untrusted and private unless `output=` says otherwise.

```python
server = await jl.mcp.connect(session, "github")
list_issues = server.tool("list_issues", effect="read_only")
issues = await run.call(list_issues, repo="acme/api")
```

---

## Journal

The `jl.journal` module reads journals.

| Function | Signature | Meaning |
|---|---|---|
| `memory` | `memory() -> Kernel` | An in-memory journal (SQLite in memory). Pass it as `journal=` to `start`, `replay`, `resume`, `entries`. It lives as long as the object. |
| `entries` | `entries(run_id: str, journal: Any = "jackline.db") -> list[dict]` | A run's entries, oldest first, after verifying the hash chain. Each dict is the entry body plus `seq` and `hash`. Raises `JournalTampered`, `RunNotFound`. |
| `runs` | `runs(journal: Any = "jackline.db") -> list[str]` | IDs of all runs in the journal, sorted. |

Opening a journal path that doesn't exist creates an empty SQLite file there. Entry kinds and fields are in the [journal format reference](journal-format.md).

```python
for e in jl.journal.entries("t-77", journal="runs.db"):
    print(e["seq"], e["kind"])
```

---

## Errors

All exceptions derive from `jl.JacklineError`, except the plain `TypeError` and `ValueError` raised for programming mistakes. Refusals derive from `jl.Refused` and carry `code`, `message`, `dimension`, `needed`, `available`, `findings`, `model_message` and `identity`.

| Exception | Raised when |
|---|---|
| `Refused` | Base class: the kernel refused before anything ran. |
| `BudgetExceeded`, `DeadlineExceeded`, `ContextTooLarge` | Budget refusals. |
| `NoPrice`, `OversizedInput` | Money can't be bounded; a tool result is too large for model context. |
| `CapabilityError`, `ManifestChanged` | No capability, or outside its limits; a pinned tool changed. |
| `PolicyViolation`, `ApprovalRequired` | A policy rule refused; it wanted a human but none is configured. |
| `ApprovalDenied`, `ApprovalExpired` | A human said no; nobody decided in time. |
| `EndorsementFailed` | `run.endorse`'s check failed. |
| `EffectFailed` | An LLM call or tool raised. |
| `HandleMisuse` | A handle was used as a plain value. |
| `StepLimit` | `run.agent` hit `max_steps`. |
| `Divergence` | Replay doesn't match the recording. |
| `JournalTampered` | The hash chain is broken. |
| `RunExists`, `RunNotFound`, `RunFinished`, `CodeChanged` | Run lifecycle errors. |

Each is described, with its attributes and how to handle it, in the [errors reference](errors.md).

---

## Other

| Name | Meaning |
|---|---|
| `jl.__version__` | The kernel's version string, e.g. `"0.1.0-dev"`. |
| `jl.errors` | Submodule with the exception classes (also exported at top level). Importable, but not in `__all__`. |
| `jl.policy` | Submodule with labels, rules and constraints (also exported at top level). Importable, but not in `__all__`. |
| `jl.journal`, `jl.mock`, `jl.mcp`, `jl.models`, `jl.approvals` | Submodules described above. |

`jackline._jackline` is the compiled kernel binding. It is private and its interface may change.
