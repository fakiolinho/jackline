# FAQ

Short answers to the questions developers ask most, with links to the details.

## General

### What is Jackline, in one sentence?

A Python library with a Rust kernel that every LLM call, tool call, approval and sub-agent goes through, so it can enforce hard budgets, tool permissions, data-flow rules and effect-bound human approvals, and keep a hash-chained journal for offline replay and crash-safe resume.

### Is it production-ready?

No. Jackline is pre-1.0 and not yet ready for production (see the [road to production](production-readiness.md)). The Python package is published on PyPI, the Rust crates on crates.io and the TypeScript package on npm (the Windows npm native package is still pending). It has a full test suite and runs in CI on Linux, macOS and Windows, with nightly real-provider checks, but it has had no external security review and has not yet been used on production traffic. Try it, read the [security model](security-model.md), and don't make it your only control.

### Which Python versions and platforms does it support?

Python 3.11 or later. CI tests on Linux and macOS and builds wheels for Linux (x86_64, aarch64), macOS (arm64, x86_64) and Windows (x64) on version tags. See [installation](getting-started/installation.md).

### Is there TypeScript support?

Yes. The TypeScript package uses the same Rust kernel through napi-rs and is published as `jackline` on npm for Node.js 20+. See the [TypeScript guide](typescript/index.md) and [API differences from Python](typescript/api.md). The Windows native npm package is still pending.

### What licence is it under?

MIT.

## Compared with other tools

### How is this different from guardrails libraries?

Most guardrails tools check *content*: they classify prompts and outputs (toxicity, PII, jailbreak or injection detection) and block or rewrite them. Jackline checks *actions*: whether a tool call is allowed, given which data influenced it, what it may cost and whether a human signed off. It doesn't try to detect injection at all; its guarantees hold even if the model obeys the attacker completely.

The approaches are complementary. Jackline doesn't make the model's text safe or correct (non-guarantees N2 and N3), which is exactly what content filters are for. Detector-based defenses on their own have been bypassed by adaptive attackers in published research (spec section 3), which is why Jackline doesn't rely on one.

### How does it compare with CaMeL and FIDES?

They are the strongest research on stopping prompt injection by design, and Jackline's data-flow model borrows from both. The differences:

- **Where enforcement lives.** CaMeL runs the agent's plan in its own Python interpreter, so it sees every branch. FIDES owns the agent loop. Jackline is a library inside your normal Python, so it uses opaque handles and a run-wide context label instead: precise where you pass handles along, conservative once your code reveals untrusted data.
- **Utility.** Jackline's basic design is the one FIDES measured as its "basic" planner: 41–45% of AgentDojo tasks against 79–83% undefended. Jackline now includes quarantined extraction (W6: tool-less extraction into constrained `untrusted_typed` fields that policies can opt into), but the full hide-and-quarantine planner (50–61%) and CaMeL (77%, measured with its policies switched off) are still ahead; the AgentDojo utility target for W6 hasn't been measured yet.
- **Scope.** CaMeL and FIDES are research code focused on injection. Jackline adds hard budgets, capabilities, MCP pinning, effect-bound approvals, a write-ahead journal, replay and crash-safe resume, as one installable library.

See [competitors.md](competitors.md) for a promise-by-promise comparison.

### Why not just use Temporal (or another durable-execution engine)?

Temporal and similar engines (Restate, DBOS, Inngest) are mature, distributed platforms for durable workflows, and they already journal LLM and tool calls so they aren't repeated on recovery. Jackline's SQLite journal is not a replacement: it has no workers, task queues, scheduling, retries or multi-machine execution.

What Jackline adds is enforcement on each call (budgets reserved before the call, capabilities, data-flow policy, approvals bound to the exact call) and an explicit in-doubt state for irreversible calls cut off by a crash. With a workflow engine, activities are retried according to their retry policy, and making a payment safe to repeat is up to you. The plan (spec decision D3) is to run Jackline *on* Temporal as a journal backend rather than compete with it; that backend doesn't exist yet.

### How is it different from the usage limits in agent frameworks?

Most frameworks count usage and stop the run when a counter passes a limit, after the spending call returned. Jackline reserves each call's worst case *before* it is sent and refuses it if that doesn't fit, so a run can't overspend (under the conditions in [spec G2](spec/guarantees.md)). Budgets are also hierarchical (a sub-agent gets a slice of its parent's budget), include a wall-clock deadline that cancels running calls, and survive resume.

### What about Nudge, BAML and Chidori?

They are agent languages or runtimes with strong replay (Chidori and Nudge especially). None reserves budgets before a call, tracks data flow, or refuses to re-run an irreversible call after a crash, according to a reading of their source code in December 2026. See [competitors.md](competitors.md).

## Using it

### Which models can I use?

Any model, through an adapter. Jackline ships an adapter for Claude through the official `anthropic` SDK (`jl.models.anthropic(client, model=...)`), with built-in prices for current Claude models. For other providers, subclass `jl.Model` and implement `execute` (and `usage` if the provider reports tokens); pass `prices=` to `jl.start` if you set a money budget. See [models in the API reference](reference/python-api.md#models).

### Can I use it without an API key, in tests?

Yes. `jl.mock.model([...])` answers from a script, and `price_as="claude-haiku-5-5"` makes it cost money as if it were that model, so budget behaviour is testable. Mocked calls pass every check and are journaled. Use `journal=jl.journal.memory()` for an in-memory journal. See [testing with replay](guides/testing-with-replay.md).

### Do I have to use `run.agent`?

No. `run.agent` is a convenience tool-using loop. You can write your own loop with `run.llm` and `run.call`; the same checks apply. A call your code makes after revealing model output carries the model's label, just as a call the model proposes inside `run.agent` does. See [agent loops](guides/agent-loops.md).

### Can I use it inside LangChain, the OpenAI Agents SDK or another framework?

Not out of the box. There are no framework integrations yet. Jackline only sees calls made through `run`, so a framework that calls the model or tools itself bypasses it. You can wrap a framework's tools as `@jl.tool` functions and route model calls through an adapter, but you lose framework features that make calls directly.

### Does it support streaming responses?

Not yet. The Anthropic adapter makes one non-streaming request per call.

### Does it retry rate-limited calls?

Jackline doesn't add retries. If your `anthropic` client retries internally, that happens inside one Jackline call and is charged by the usage the final response reports. A failed call raises `EffectFailed`; whether to try again is up to your code, and each try is a new, budgeted call.

### Can the model see its remaining budget?

Yes, if you show it: `run.remaining` returns what is left (`usd`, tokens, `steps`, `seconds`), and you can put it in a prompt.

## Security and data

### Does Jackline send my data anywhere?

No. The kernel does no network I/O; it writes only to the journal file you choose (default `jackline.db` in the current directory). There is no telemetry. Model calls go through the client object you pass in, with your credentials. Tools and MCP sessions are your code.

Journals store prompts, tool arguments and results in plain text. Protect them like any sensitive log.

### Can Jackline stop my own code from calling an API directly?

No. It is a library in your process, so it only governs calls made through `run` (non-guarantee N1). `jackline check` flags common direct calls (`requests`, `httpx`, `subprocess`, model SDKs) in agent functions, but it is a best-effort lint.

### What does strict labelling cost in practice?

On AgentDojo with a scripted perfect model, Jackline's conservative design let 40.2% of legitimate tasks complete, against 99.0% undefended, while executing 0 of 935 attacks from a fully hijacked model. Tasks that read untrusted data and then act on it are refused by design; in approve mode they need about one human approval per task on average. See [benchmarks](benchmarks.md).

To keep more work flowing:

- pass handles into prompts and tool arguments instead of revealing them;
- declare per-field labels with `jl.fields(...)`, so trusted fields stay trusted;
- endorse values with a trusted check (`run.endorse(..., check=...)`);
- use `otherwise="approve"` to send borderline calls to a human instead of refusing.

### Is replay really deterministic if models aren't?

Yes, because replay never calls the model. It returns the recorded output of every call and fails with `Divergence` if your code asks for a different call. It is a check that your code still makes the same decisions given the same outside answers, not a re-run of the model.

### What happens if my process crashes in the middle of a payment?

Resume the run with `jl.resume`. Completed calls return their recorded results; read-only and idempotent calls that were cut off run again with the same idempotency key; an irreversible call that was cut off is never re-run automatically. Its tool's `reconcile` function is asked whether it went through, and without a clear answer the run stops as `in_doubt` for a person to settle with `jl.resolve`. See [crash recovery](guides/crash-recovery.md).

## Performance

### How much overhead does it add?

Not benchmarked rigorously yet. The design target is under 100 µs of kernel time per effect, excluding the journal write. Each allowed call writes two journal entries with SQLite `synchronous=FULL`, and the write-ahead fsync usually dominates; informal tests on a laptop measured on the order of a millisecond per tool call in total. An LLM call takes seconds, so the overhead is small next to it, but a tight loop of trivial tool calls will notice it.

### Does it make agents faster?

No (non-guarantee N8). It may enable speed-ups later, but none are promised.
