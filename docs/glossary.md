# Glossary

The terms used across the Jackline docs, with the API names they correspond to.

## Account

A budget ledger entry. The run is account `0`; each sub-run gets its own account, carved from its parent's. Journal entries record which account an effect was charged to.

## Agent function

Your `async def agent(run, *args)`. Its first argument is the [run](#run); everything it does to the outside world goes through it.

## Approval

A human's decision on one specific call, requested when a policy rule says `otherwise="approve"` (or `approve_if_untrusted`), or when a capability [requires approval](reference/python-api.md#jlcapability). Bound to the call's [approval digest](#approval-digest), single-use, and expiring. See [concepts/approvals.md](concepts/approvals.md).

## Approval digest

A hash of the effect (kind, target, arguments), each argument's label, the call label, the run ID and the capability used. A decision applies only to a call with the same digest, so changing an argument, its provenance, the capability or the run invalidates the approval.

## Approver

A function `approver(request) -> Decision` you pass to `jl.start` or `jl.resume`. It returns `jl.approve()`, `jl.deny()` or `jl.pause()`. `jl.approvals.pause()` is a ready-made approver that always pauses.

## Call identity

A stable name for an effect within a run: its [task path](#task-path) and its position in that task, written `root#3` or `root/0/1#0`. Used to match calls in replay and resume, as the approval ID, and to derive the idempotency key. It doesn't depend on timing.

## Call label

The label a tool call is decided under: the run's [context label](#context-label), or for a call a model proposed, the context label joined with the label of that model's output. Policy rules check it.

## Canonical encoding

Deterministic CBOR (RFC 8949 section 4.2.1, with every float as 64-bit), used before any value is hashed, so the same data always produces the same bytes. See [journal format](reference/journal-format.md#canonical-encoding).

## Capability

Permission to call one tool, held by a run or sub-run. Obtained with `run.grant(tool)` (or implicitly by `run.call(tool, ...)`). It can only be [narrowed](#narrowing). Without one, a tool can't be called, whatever the model asks for. See [concepts/capabilities.md](concepts/capabilities.md).

## Code version

A string you pass as `code_version=` to identify the code that recorded a run (`"git"` uses the current commit). Resuming with a different one is refused unless you pass `allow_code_change=True`.

## Context label

The label of everything a run's code has [revealed](#reveal), combined. It starts trusted and public and only rises. Every tool call carries it, because code that read untrusted data may have been steered by it. Available as `run.context_label`. A sub-run starts with its parent's.

## Declassify

`run.declassify(handle, to=readers, reason=...)`: returns a handle to the same value with new [readers](#readers) and no [tags](#tags). Lowers confidentiality, not integrity. Journaled.

## Divergence

A replay (or resume) that doesn't match the recording: a different call at some position, a missing or extra call, or a different return value. Raised as `jl.Divergence`, naming the first mismatch. Replay never falls back to live calls.

## Effect

Anything that touches the outside world or is nondeterministic: an LLM call, a tool call, reading the clock (`run.now`), a random number (`run.random`, `run.uuid`), or starting a sub-run. Every effect goes through the kernel and is journaled.

## Effect class

How a tool behaves if a call has to be repeated after a crash: `read_only` (safe to repeat), `idempotent` (safe with the same idempotency key) or `irreversible` (never repeated automatically; the default). Declared with `@jl.tool(effect=...)`.

## Endorse

`run.endorse(handle, reason=..., check=...)`: returns a handle to the same value marked trusted. With `check`, a trusted verifier tool must return `True` first; without it, your code vouches for the value. Raises integrity only; readers and tags are kept. Journaled.

## Finding

One reason a policy rule fired: `{"rule", "rule_index", "why"}`. Refusals and approval requests carry their findings.

## Grant

Giving a run a capability for a tool (`run.grant`). Only tools allowed by `jl.start(grants=...)` can be granted, and only by the top-level run. Also the journal entry kind `grant_issued`.

## Handle

What `run.llm`, `run.call` and `run.agent` return instead of a plain value: a reference to a value held by the kernel with its label. You can pass it into prompts and tool arguments, or take parts of it (`h.field`, `h["x"]`), without reading it. Reading it requires [reveal](#reveal). `jl.Handle`.

## Hash chain

Each journal entry's hash covers the previous entry's hash and its own canonical encoding (BLAKE3), so edits and removals in the middle of a run are detected on read.

## Host

Your Python program, which embeds the kernel. "Host effects" are `run.now`, `run.random` and `run.uuid`.

## Idempotency key

A key derived from the run ID and the call identity, the same every time the same logical call runs, including after a crash. Tools receive it in `EffectContext.idempotency_key` and should pass it to APIs that deduplicate.

## In doubt

The state of an irreversible call whose intent was journaled but whose result wasn't, because the process crashed in between: it may or may not have happened. Jackline never re-runs it automatically. A run that reaches one without an answer ends with `status="in_doubt"`.

## Integrity

The trust part of a label: `trusted` (from you, the user, or a source you declared trustworthy) or `untrusted` (influenced by the outside world, including any model that read such content). Combining values takes the lower integrity.

## Intent

The journal entry written durably *before* an effect runs, recording what is about to happen, its digest, its reserved cost and the context it was decided in. Write-ahead intents are what make in-doubt detection possible.

## Journal

The append-only, hash-chained record of every run: a SQLite file (`jackline.db` by default) or an in-memory database from `jl.journal.memory()`. See [journal format](reference/journal-format.md).

## Journal entry

One record in a run's journal, numbered from 0: `run_started`, `intent`, `result`, `refused`, `grant_issued`, `reveal`, `relabel`, `approval_requested`, `approval_decided`, `in_doubt_resolved`, `resumed`, `sub_run_started`, `sub_run_ended` or `run_ended`.

## Kernel

The Rust core that makes every decision (capabilities, policy, budgets, approvals, labels) and writes the journal. It does no I/O of its own besides the journal; your Python code executes the effects it allows.

## Label

What Jackline knows about a value: its [integrity](#integrity), its [readers](#readers), its [tags](#tags), and its sources (the effects it came from, like `read_email@root#1`). Tools declare their output label with `jl.trusted()`, `jl.untrusted()` or `jl.fields(...)`.

## Mediated effect

An effect made through `run`. Jackline's guarantees cover only mediated effects; a direct `requests.get` in your code is not one.

## Narrowing

Deriving a more limited capability with `cap.narrow(max_calls=..., args=..., expires=...)`. The new capability is checked together with all its ancestors, so narrowing can only remove permissions.

## Policy

A list of declarative rules (`requires_trusted`, `no_flow`, `approve_if_untrusted`) checked by the kernel on every tool call; the strictest outcome wins. `jl.Policy`. See [policy rules](reference/policy-rules.md).

## Readers

The confidentiality part of a label: who may receive the value. `public`, or a set of principals (`jl.readers.only("alice@corp.com")`); an empty set is private. Combining values keeps only the readers allowed by both. `no_flow` uses readers to decide where tagged data may go.

## Reconcile

A function an irreversible tool can provide, `reconcile(args, idempotency_key)`, which `jl.resume` calls to ask whether an in-doubt call went through. It returns `jl.committed(value)`, `jl.not_committed()` or `jl.unknown()`.

## Refusal

The kernel's decision not to run an effect, made before anything is sent or charged. Raised as a subclass of `jl.Refused`, journaled, and repeated identically in replay.

## Replay

Re-running an agent against a recording with `jl.replay`: every effect returns its recorded result and nothing is executed. Used to test that code still makes the same decisions.

## Reservation

The worst-case cost the kernel sets aside before an effect runs (tokens, money, steps). If it doesn't fit, the effect is refused. After the effect, the actual cost is charged and the rest released.

## Resolve

Settling an in-doubt call by hand with `jl.resolve(run_id, identity, committed=..., value=...)`, for example after checking with a payment provider.

## Resume

Continuing a crashed, paused or in-doubt run with `jl.resume`. The agent runs again from the start; recorded results are reused, and new work is appended to the same journal.

## Reveal

Reading a handle's value with `run.reveal(handle)`. It raises the run's context label to include the value's label, permanently, and is journaled when it changes the label.

## Run

One execution of an agent function, with its own budget, grants, policy and journal record. `jl.Run`, created by `jl.start`, `jl.replay` or `jl.resume`.

## Run ID

The name of a run in a journal, chosen with `jl.start(run_id=...)` or generated (`run-` plus 12 hex characters).

## Step

One LLM or tool call, counted against `Budget(steps=...)`. Host effects and refused calls don't count.

## Sub-run

A run inside a run, started with `run.spawn(budget, grants=[...])`, with a budget slice carved from its parent and only the capabilities passed to it. Unused budget returns to the parent when it ends. `jl.SubRun`.

## Tags

Free-form markers on a label, such as `secret:payroll` or `pii`, declared on tool output. Combining values keeps all tags. `no_flow` rules match them with patterns like `secret:*`; `declassify` removes them.

## Task path

Which concurrent branch issued an effect: `root`, `root/0/1` for the second branch of the first `run.gather`, `root/s0` for the first sub-run. Part of the call identity.

## Tool

A function declared with `@jl.tool`, with an effect class, an optional cost, an output label and an optional `reconcile`. `jl.Tool`. MCP tools become tools through `jl.mcp`.
