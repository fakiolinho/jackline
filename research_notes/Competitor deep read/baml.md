# Competitor deep read: BAML (BoundaryML)

**Date:** 2026-12-02
**Target:** https://github.com/boundaryml/baml (shallow clone of `canary` HEAD, read only, nothing built or run)
**Kedge reference:** `docs/spec/guarantees.md` (G1–G9, N1–N8, open decision D6)

All repo paths below are relative to the repo root. "New BAML" means the `baml_language/` workspace (the bex VM, `baml-bridge` packages, version 0.26.x). "BAML v0" means the legacy `engine/` runtime (`baml-py` 0.226.x, the `baml_client` generator, `fern/` docs at docs.boundaryml.com).

---

## 0. Orientation: there are now two BAMLs

This matters more than anything else in this note.

| | BAML v0 (legacy) | New BAML ("the programming language for agents") |
|---|---|---|
| Code | `engine/` (`baml-runtime`, `language_client_python`, ...) | `baml_language/` (`bex_vm`, `bex_engine`, `baml_builtins2`, `bridge_cffi`, `sdks/*`) |
| Python package | `baml-py` 0.226.3 (`engine/language_client_python/pyproject.toml`) | `baml-bridge` 0.26.0 (`baml_language/sdks/python/pyproject.toml`), generated package `baml_sdk` |
| Status | Maintenance. Changelog brands it "BAML v0" since 0.225.0 (#4297); recent releases are security and bug fixes only (`CHANGELOG.md`) | Active. Nightly and weekly canary channels (`baml_language/RELEASING.md`); dozens of compiler/MIR/native-backend PRs open this week |
| Shape | DSL of `function`/`class`/`client<llm>` blocks; Jinja prompts; a generated client calls the Rust runtime | Full statically typed language with a VM, green threads, interfaces, reflection, stdlib for agents. LLM functions desugar to ordinary functions. `client<llm>` blocks are removed |
| Docs | `fern/` (docs.boundaryml.com) | `skills/baml-core/SKILL.md`, `baml describe` in the CLI, stdlib source in `baml_language/crates/baml_builtins2/baml_std/` |

The download figures from earlier research (~541k PyPI, 1.66M npm per month, ~9.6k stars) are overwhelmingly **v0** (`baml-py`, `@boundaryml/baml`). The new `baml-bridge` packages are canary-stage. So BAML's installed base uses v0's hooks; BAML's future, and everything relevant to agents (tool loop, journal, MCP, durability, sandboxes), is in the new language.

---

## 1. Guarantee-by-guarantee comparison

### G1. Complete mediation

**What BAML does now (new BAML).** Structurally, BAML is closer to complete mediation than any Python framework, and closer than Kedge can be as a library:

- Every external or nondeterministic operation in a BAML program is a **sys-op**. The VM yields `VmExecState::SysOp`, and the engine dispatches it through a single table of function pointers (`SysOps`, about 125 variants: env, stdio, HTTP client and server, processes, sleep, fs, TCP/UDP/WebSocket, time, random, host callbacks). This is described in the durable design doc from PR #4956 (`documents/durable-functions-design.md`, section "All external effects pass through one dispatch point", citing `bex_engine/src/lib.rs:6999`), and visible in `baml_language/crates/sys_ops/`, `sys_native/`.
- LLM clients, retry, fallback, round-robin and stream relay are **written in BAML** on top of the HTTP sys-ops (`baml_std/ai/ns_clients/clients.baml`, `openai/`, `anthropic/`, ...). So an LLM call is not a privileged path. It is ordinary BAML code that ends in `baml.http.send`.
- The agent loop is the `ai.Agent` class implementing `ai.Runner` (`baml_std/ai/runner.baml`). Tools run only through `Agent._run_one_tool`, which looks the name up in the spec's `Toolbox`. A tool name the model invents is journaled as `ToolFailed: tool is not in the active toolbox`.

**Limits.**

- Nothing *checks* anything at the sys-op point today. There is no policy hook there. The `SysOps` table is chosen when the runtime is built (`bridge_cffi/src/lib_native.rs:106` hard-codes `bex_project::SysOps::native()`), so a Python host cannot install its own provider.
- Mediation of LLM calls is only "by convention of the stdlib". A user can call `baml.http.fetch` directly or write their own `ai.Client`. Nothing forces a budget or capability check in between.
- Host callbacks (Python functions passed into BAML as tools or closures) are opaque to the VM once called.

**In flight.** BEP-063 "Sandboxes" (status **Proposed**, `typescript2/app-website/components/home/roadmap.tsx`, https://beps.boundaryml.com/beps/63). Proposed syntax from the website mock (`typescript2/app-website/components/home/improve.tsx:519`): `sandbox.new(max_memory = 2 GB, deadline = 30s, allow = [FsRead]).run(() -> agent(task))`, with `IoDenied` and `MemoryExceeded` outcomes, "everything not allowed is denied", <20 µs to start. That is mediation at the sys-op layer, in-process, which is exactly what Kedge says it cannot do as a library (N1).

### G2. Hard, hierarchical budgets

**What BAML does now.**

- **Steps:** `ai.Agent.new(max_steps = 12)` throws `ai.errors.StepBudgetExceeded` (`runner.baml`). Schema repair re-asks are capped by `schema_attempts` and do not count as steps.
- **Futility breaker:** three identical tool failures (`name|message`) end the run (`runner.baml`, `_run_steps`).
- **Deadlines:** per-attempt LLM deadlines (`ai.LlmTimeoutOptions`: total, connect, first-token, between-tokens; `baml_std/ai/timeouts.baml`). Per-invocation host deadline and cancellation through BEP-81 controls, `_baml={"timeout_ms": ..., "cancel": CancelToken, "trace": ...}`. The deadline propagates into re-entrant calls and is **not reset** by a nested call with a longer timeout (`sdk_tests/.../test_invocation.py::test_deadline_reentry_does_not_reset_budget`). Encoding time counts against the deadline (`test_encoding_time_counts_against_deadline_python_only`). Cancel tokens form a tree (`baml.spawn.CancelToken`, `baml.spawn.Root`).
- **Retries:** `ai.clients.Retry.new(max_attempts = 3, backoff = Backoff.new(...))`.
- **Usage reporting, after the fact:** `ai.RunResult.usage` sums `ModelUsage` per model; `on_event` gets `ModelCall` with usage, timing and raw HTTP. PR #5073 (merged) moved cost to network spans in recordings, so Boundary Cloud computes cost from stored response bodies. PR #5778 (open) adds usage to `baml run` JSON output.
- **Memory:** the VM has a GC allocation budget (`bex_vm_types/src/meter.rs`), not a user-facing cap.

**Limits.** No token, USD or context budget. No reservation before a call (nothing reads `max_tokens` and refuses). No price table in the stdlib (grep for price/usd/cost finds nothing relevant). No budget carving for sub-agents or `spawn`. `on_event` cannot be used for enforcement, because `ai.events.guard` swallows listener errors ("A listener that throws can't fail the run", SKILL.md; `test_on_event.py::test_on_event_plain_call_raising_listener_does_not_fail`). The docs say you build budgets yourself: "To add cross-cutting behavior (metering, caching, replay, budgets), write a class that `implements ai.Runner`" (`skills/baml-core/SKILL.md`, "Running AI functions").

**In flight.** BEP-063 adds memory and deadline caps per sandbox. The durable cloud doc mentions "quotas ... and spend limits before accepting unbounded work" and "proxied model/tool usage" metering (`documents/durable-cloud-architecture.md`, "Usage and billing"). That is a platform quota, not a per-run hard budget. Boundary Cloud's pricing page lists "Usage caps: coming soon", which refers to its own ingest billing.

### G3. Least-privilege tools (capabilities)

**What BAML does now.** Tools are plain BAML functions turned into `ai.tools.Tool` values by reflection (`baml_std/ai/ns_tools/tools.baml`). The only scoping is **toolbox membership**: a spec carries a `Toolbox`, and a name not in it fails. Arguments are schema-aligned (`_typed_arguments` → `baml.sap.coerce`) and type-checked by `reflect.call_any`. Per-tool `on_error` (Report or Raise).

**MCP is in the new stdlib** (`baml_std/ai/ns_mcp/mcp.baml`): `ai.mcp.Connection.connect(name, command, args)` spawns a stdio server, handshakes (protocol `2025-06-18`), and `tools()` turns the catalog into `raw_tool`s whose handlers proxy `tools/call`. MCP calls are journaled and visible to `on_event` like any tool. So issue #1920 ("how to integrate the MCP server?", open since 2025-05-07) is effectively answered in new BAML, although the issue is still open and v0 has no MCP.

**Limits.** No attenuation (argument constraints, use counts, time windows, read-only modes). No per-sub-agent subsets beyond passing a smaller toolbox. No human step for widening. No task-scoped credentials. MCP tool lists are **not pinned or hashed**: `tools()` re-reads `tools/list` and trusts names, descriptions and schemas, and there is no rug-pull detection. Only stdio transport.

**In flight.** BEP-063's IO allow-list (`allow = [FsRead]`) is capability-like, but at the level of sys-op classes (filesystem, network), not individual tools or arguments.

### G4. Data-flow policy (labels)

**Nothing.** No integrity or confidentiality labels, no taint tracking, no planner/quarantine split. The closest feature is `@trace.redact` / `@@trace.redact`, which keeps a field out of *recordings*, and the SKILL notes it "does not follow copies" (`skills/baml-core/SKILL.md`, "Tracing"). That is observability hygiene, not flow control. No issue or PR proposes labels. The roadmap item "Formal verification: prove a rule holds for every input" (status *Researching*) is the only adjacent idea.

Note: BAML's typed VM, reflection and single sys-op choke point would make label propagation much easier to build than in Python. If they ever wanted G4, they could do it more soundly than a library can.

### G5. Approvals bound to the exact action

**Nothing shipped.** There are no approval primitives in the stdlib (grep for approv/confirm in `baml_builtins2/baml_std` is empty). A developer can write a tool whose body asks a human through a host callback, but nothing binds the approval to an argument digest or renders a kernel-side description.

**In flight.** The durable design lists **signals** ("A run can await a named external event, such as a human approval. The run is parked in storage") as a capability of the cloud runtime (`documents/durable-functions-design.md`, "Cloud execution"). That is the parking mechanism for human-in-the-loop, not effect-bound approval semantics.

### G6. Write-ahead, tamper-evident journal

**What BAML does now.**

- `ai.Journal` (`baml_std/ai/journal.baml`) is an **in-memory**, append-only list of typed events (`RunStarted`, `AssistantMessage`, `ModelCall`, `ToolRequested`, `ToolCompleted`/`ToolFailed`, `UserMessage`, `FinalProduced`). The runner is its only writer. `ToolRequested` is appended *before* the tool runs, so the ordering is intent-then-result. But it lives on the heap and is returned in `RunResult.journal`. It is not persisted or hash-chained.
- **Recordings** (`btel_*` crates, `baml local recordings query`): every `baml run`/`baml test` writes protobuf recordings of spans, captured values, raw network events, type arguments and build identity. You can query them with SQL and upload them to Boundary Cloud. This is a very good *flight recorder*. It is telemetry, though: written as spans complete, with no write-ahead guarantee, no hash chain, and redaction and sampling options.

**In flight.** PR #4956 (draft, open since 2026-09-21, last updated 2026-09-21, **conflicting** with the base branch) is a design milestone "M2: effect journal": "A journaling `SysOps` provider appends an intent record before an effect and a result record after it ... After a crash, the loader restores the latest snapshot and answers sys-ops from the journal tail" (`documents/durable-functions-design.md`, "Effects and exactly-once behavior"). It is designed, not built.

### G7. Faithful replay

**What BAML does now.** Replay exists at the **single-call** level: `F@parse(saved_reply)` / `spec.parse(json)` re-parses a recorded model reply with no network, and the documented workflow turns a failing recorded call into a test (`skills/baml-core/SKILL.md`, "Debugging a recorded call"). The SDK test harness has a replay server (`sdk_tests/harness/llm_recordings/`, `sdk_tests/fixtures/llm_functions/baml_src/ns_replay/replay_server.baml`). A fake `ai.Client` can return scripted turns.

**Limits.** No whole-run replay from a journal, no divergence detection, no cut-point replay.

**In flight.** PR #4956 adds **fork** (load one snapshot twice), "stepping back to an earlier checkpoint from the timeline", and, in M2, journal-tail replay with divergence detection keyed by thread and sequence number. On divergence it "falls back to at-least-once behavior from the snapshot", which is the opposite of Kedge's "divergence fails loudly".

### G8. Safe resume (no duplicated side effects)

**What BAML does now.** Two pieces of real substance:

- `ai.errors.RetrySafety { Safe, Unknown, Unsafe }` on every `Failure` (`baml_std/ai/ns_errors/errors.baml`): "Safe: failed before anything could commit; Unknown: request sent, outcome never observed; Unsafe: effects happened; never blind-replay". `Retry` and `Fallback` only retry when `retry_safety() == Safe` (`ns_clients/clients.baml`, `_may_try_again`). This is the in-doubt concept, applied to LLM retries.
- No resume at all today. If the process dies, the run is lost.

**In flight (PR #4956).** A **VM snapshot** model, not journal-and-replay: the paused run's stacks, reachable heap, futures and cancel tokens are encoded pointer-free (565-byte demo snapshot, 0.07 ms write) and resumed on any machine, O(heap) not O(history), "no determinism constraint on user code". Durable sleep, `remote_*` calls, fork, and a content-addressed program store are included. The design doc admits plainly: "Snapshots give at-least-once effects. If a process crashes after an HTTP POST and before the next snapshot, recovery repeats the POST." Planned fixes: idempotency keys from (run id, thread id, per-thread sequence) sent as an `Idempotency-Key` header, the M2 effect journal, and a cloud "platform-held requests" proxy that stores LLM responses under the idempotency key so a crash mid-call is billed once. Known limits in the PR: **"LLM calls are untouched"**, host callbacks and live HTTP/SSE handles block snapshots, globals are not captured, and `durable` is still a substring of a function name. There is no effect class (`read_only`/`idempotent`/`irreversible`), no in-doubt resolution by reconciliation or human, and nothing like the ACRFence rule (never re-ask the model after its decision has acted).

### G9. Code changes and in-flight runs

**What BAML does now.** Recordings carry the BAML version and build identity (`baml.ctx.baml_version` in context metadata; PR #5821 open, "link spans of runtime-compiled code to their build"). Nothing to resume, so nothing to protect.

**In flight (PR #4956).** The POC refuses to load a snapshot unless program hash and runtime build id match exactly (= Kedge strict mode). The design proposes per-function content hashes and per-yield-site frame-shape descriptors, so a run can migrate to new code only when the frames it is parked in are unchanged or compatible, otherwise stays pinned (`durable-functions-design.md`, "Code versions"). That is more principled than journal-identity matching for VM state, and something Kedge cannot do because it does not own the host's stack.

### Summary table

| | Now | In flight | Gap vs Kedge |
|---|---|---|---|
| G1 mediation | Single sys-op choke point; LLM and tools are stdlib code; no checks there | BEP-063 sandbox (Proposed) | No policy hook; host cannot plug a provider |
| G2 budgets | `max_steps`, `schema_attempts`, deadlines with propagation, retries, usage after the fact | Sandbox memory/deadline; cloud quotas | No token/USD/context reservation; no hierarchy |
| G3 capabilities | Toolbox membership; MCP over stdio (new stdlib) | Sandbox IO allow-list | No attenuation, no MCP pinning, no task-scoped creds |
| G4 labels | none (`@trace.redact` only) | none | Full gap |
| G5 approvals | none | "signals" in durable cloud design | Full gap |
| G6 journal | In-memory `ai.Journal`; SQL-queryable recordings | M2 effect journal (designed) | Not durable, not write-ahead, not hash-chained |
| G7 replay | Per-call `@parse` replay; fake clients | Fork, step-back, journal-tail replay | No whole-run replay, divergence falls back silently |
| G8 resume | `RetrySafety` enum; no resume | VM snapshots, idempotency keys, LLM proxy | At-least-once; no effect classes, no in-doubt |
| G9 versioning | build ids in recordings | Exact hash match; frame-shape migration | Comparable or better in design |

---

## 2. Question 1: what Kedge should borrow

1. **`RetrySafety {Safe, Unknown, Unsafe}` on every error.** This is G8's in-doubt state, generalized to every failure type. Kedge should put the same three-valued field on its own errors and drive retry (and resume) from it, not from error class names.
2. **Schema-aligned parsing (SAP) and typed outputs.** `baml.sap.parse/coerce` is BAML's original moat. Kedge should not rebuild it. It should accept already-typed outputs (Pydantic) and, through interop (below), let BAML users keep SAP. One idea worth copying: BAML aligns *tool arguments* through the same parser (`_typed_arguments`), so the model's JSON is coerced to declared types before `reflect.call_any` validates it. Kedge's G4 per-argument policy check should run on the coerced, typed arguments, not on raw JSON.
3. **"Spec" as a first-class unrun call.** `F@spec(args)` is an immutable value with `.build_request()` (no I/O), `.parse(reply)`, `.call(client=)`, `.prompt()`, `.output_type()`. That is exactly the shape of Kedge's intent record: canonical inputs that can be digested (payload digest), rendered for an approver, and replayed. Kedge's `run.llm(...)` should build a similar inspectable intent object before execution.
4. **The `Runner` / `Client` split.** The client does one request and never writes the journal or runs tools. The runner owns the loop, tool execution, budgets and the journal. Kedge's kernel is conceptually "the runner", and Kedge's provider adapters should be BAML-style clients with this narrow contract (`render` with no I/O, `invoke`).
5. **Recordings → test workflow.** `baml local recordings query` (SQL over spans) plus "find failing span → get its types as code → `F@parse` the recorded reply in a `test`" is the best incident-to-regression UX in the space. Kedge's cut-point replay (G7) should ship with the same three-step recipe and SQL access to the journal (SQLite makes this nearly free).
6. **Deadline semantics from BEP-81:** re-entry never extends a deadline, encoding time counts, a zero timeout never enters a callback, a pre-cancelled token never starts work. These are precise, testable rules. Copy them into G2's deadline section and the conformance tests.
7. **Event stream with a guarded listener** (`on_event` + `ai.events.guard`). Kedge should offer an observer channel that cannot fail the run, kept strictly separate from the policy channel that can.
8. **Per-tool error mode** (`Report` lets the model adapt; `Raise` stops the run) and the **futility breaker** (three identical failures stop the run). Cheap budget-protection heuristics worth having in Kedge as policy defaults.
9. **SDK parity testing.** One spec of conformance cases (`sdk_tests/specs/host_tracing.py`, `SDK_PARITY_LINT` markers) checked in every host language. Kedge needs this when it adds TypeScript.
10. **Client registry (v0) / `spec.call(client=)` (new).** Swapping the model per call without touching the function is something users clearly want. Kedge's budget reservation must handle a client chosen at call time, including fallback chains (reserve for the most expensive member, as G2 already says).

---

## 3. Question 2: what Kedge promises that BAML doesn't, and how likely BAML is to add it

| Kedge promise | BAML evidence | Likelihood within ~12 months |
|---|---|---|
| G4 data-flow labels | No issue, PR or BEP. Not on the website roadmap | **Low.** Nothing points there. Their focus is language, compiler, native backend, durability |
| G5 effect-bound approvals | Only "signals" in the durable cloud design | **Low to medium.** They will get "await a human" as a durable primitive; digest-bound, kernel-rendered, rate-limited approvals are not in sight |
| G2 hard token/USD budgets with reservation and sub-run carving | SKILL explicitly says "write your own `ai.Runner`" for budgets; usage is tracked post hoc; cloud doc mentions quotas/spend limits | **Medium.** A stdlib `BudgetRunner` would be easy for them, and they already have usage per call. Hierarchical reservation at `max_tokens` worst case is not discussed |
| G3 attenuated capabilities, MCP pinning | Toolbox membership only; BEP-063 IO allow-list | **Medium for coarse IO allow-lists** (BEP-063, Proposed). **Low for per-tool argument attenuation and MCP pinning** |
| G6 durable write-ahead, hash-chained journal | M2 effect journal designed in PR #4956; recordings are telemetry | **Medium.** Durable is on the public roadmap as "Prototype", but the PR has been a conflicting draft for 10 weeks. Hash chaining/tamper evidence is not mentioned anywhere |
| G7 faithful replay, loud divergence | Design falls back to at-least-once on divergence | **Medium** for fork and step-back; **low** for strict divergence failure as a guarantee |
| G8 effect classes, in-doubt resolution, no re-ask after commit | `RetrySafety` exists; idempotency keys and LLM response proxy designed | **Medium.** They understand the problem (the doc cites Temporal, Restate, DBOS, Absurd), but the first version is explicitly at-least-once and "LLM calls are untouched" |
| G9 strict code-version refusal | POC already refuses on hash mismatch | **High**, and their migration design is better than Kedge's lenient mode |
| A Python library that wraps *existing* Python agent code | BAML wants you to write the agent in BAML ("Keep AI-related things and workflow logic in BAML as much as possible", SKILL.md) | **Never.** This is a deliberate product difference |

Overall: BAML's direction is **durability and isolation through owning the runtime** (snapshots, sys-op sandbox, native compilation). It is not moving toward **security policy** (labels, approvals, attenuated capabilities). The overlap risk is G1/G2/G3 (coarse) and G6–G9. The non-overlap is G4/G5 and "works with any Python code".

One strategic caution: if BEP-063 ships, BAML can make a claim Kedge cannot. Inside the BAML VM, *every* IO goes through sys-ops, so a sandbox there has no N1 escape hatch. For agents written in BAML, BAML's enforcement boundary is strictly stronger than an in-process Python library's.

---

## 4. Question 3: interop. Can Kedge run underneath BAML functions?

There are four candidate integration points. They differ by BAML generation.

### A. HTTP-level interception (both generations): a local Kedge LLM gateway

Point the BAML client's `base_url` at a Kedge loopback endpoint (`openai.ChatClient.new(base_url = ...)` / `ai.Credential` in new BAML; `ClientRegistry.add_llm_client(..., options={"base_url": ...})` or `client<llm>` options in v0). Kedge forwards to the real provider after: capability check (which models), budget reservation from `max_tokens` + counted input, journal intent, then journals the result and settles.

- **Works:** budgets (G2) for LLM calls, journal of every request/response (G6), replay of LLM calls by serving recorded responses (G7; BAML's own test harness does exactly this with a replay server), deadlines. Streaming works because Kedge proxies SSE and can count tokens as they pass.
- **Breaks or degrades:**
  - *Retries and fallbacks* happen inside BAML, so Kedge sees N independent requests. That is fine for budgets (each is reserved). Call identity, though, must come from a header Kedge can trust. BAML does not send one, so Kedge must derive identity from a per-run session token in the URL or API key plus a sequence number, and parallel `spawn` breaks sequence stability (G7's "parallel order doesn't matter" fails).
  - *Fallback across providers* needs Kedge to speak every provider's wire format (OpenAI, Anthropic, Gemini, Bedrock with SigV4 signing, which a proxy breaks unless Kedge re-signs).
  - *Tools are invisible.* BAML runs tools in-process (`Agent._run_one_tool`). Kedge would see the model *request* a tool in the response body, but not the execution. So G3, G4, G5, G8 for tools are impossible at this layer. At best Kedge could strip or deny tool_use blocks in responses, which BAML would then journal as a different reply.
  - Labels (G4) cannot attach to values inside the BAML heap.
- **Feasibility: high, low value.** About a week for OpenAI-compatible plus Anthropic. It delivers "budget + journal for LLM calls", nothing for tools. It is the same play as an LLM gateway (LiteLLM, Portkey), which is a crowded category.

### B. v0 modular API: `b.request.F(...)` → Kedge → `b.parse.F(...)`

v0 exposes `b.request.Fn(args)` (rendered HTTP request, no I/O), `b.stream_request.Fn`, `b.parse.Fn(text)` and `b.parse_stream.Fn` (`fern/01-guide/05-baml-advanced/modular-api.mdx`; streaming modular requests unsupported for Bedrock). A Kedge Python adapter can turn this into a mediated effect: `req = b.request.F(...)`, then `run.llm(req)` (all of G1's ordered checks, with a real payload digest from the rendered request), then `b.parse.F(reply)`.

- **Works:** everything G1–G9 promises for the LLM call. The intent is a fully rendered, digestible request. Tools in v0 are modelled as union return types that the *host* dispatches, so tool execution is already in Python and can go through `run.tool(...)` with full capability, label, approval and effect-class handling. This is the cleanest fit of any option.
- **Breaks:** BAML's own `retry_policy` and `fallback`/`round-robin` strategies do not run (the modular API sends one request). Kedge must supply retries (deferred in Kedge's spec, section 6) or the user loses them. v0 `Collector`/`on_tick`/Boundary Studio tracing lose the network call, because BAML no longer makes it. Streaming must be reassembled by the adapter into `b.parse_stream` partials.
- **Feasibility: high.** A thin `kedge.integrations.baml_v0` adapter (generate a wrapper per function from `b.request`/`b.parse` names). It reaches the 541k/month installed base today. **Recommended first.**

### C. New BAML: host-driven spec (`F_spec(args).build_request()` → Kedge → `spec.parse(...)`)

New BAML's Python SDK projects `F_spec` per LLM function (`FUNCTION_SPEC_STREAMING_DESIGN.md`). `BamlFunctionSpec` has `build_request_sync/async`, `parse`, `call(client=)`, `prompt`, `tools`, `output_type` (`baml_language/sdks/python/src/baml_bridge/_function_spec.py`). This is option B for new BAML. Kedge drives the loop, and tool calls come back to Python.

- **Breaks:** you lose BAML's `ai.Agent` loop (tool execution, repair re-asks, journal, `on_event`) and its client wrappers (Retry/Fallback). If the user wrote agent logic *in BAML* (multi-step workflows, `spawn`, BAML-native tools, MCP via `ai.mcp`), none of it is mediated. Only single LLM functions called from Python are.
- **Feasibility: high technically, partial in coverage.** Good for "BAML as a typed prompt library, Kedge as the agent runtime". Poor for "BAML as the agent language", which is BAML's stated direction.

### D. New BAML, inside the language: a `KedgeClient` / `KedgeRunner` written in BAML that calls into the Python kernel

New BAML explicitly invites this: "To add cross-cutting behavior (metering, caching, replay, budgets), write a class that `implements ai.Runner` ... To fake or wrap a model, write one that `implements ai.Client`" (SKILL.md). Python callables can be passed into BAML and invoked from it (`sdks/python/README.md`, "Python callback execution"). So Kedge could ship a small BAML package:

- `kedge.Client implements ai.Client, ai.stream.StreamingClient`: wraps an inner client. `invoke` calls a host callback `kedge_reserve(render(input))`, which returns a reservation or throws a typed refusal. Then it calls `inner.invoke`, then `kedge_settle(turn.all_calls())`. Retries and fallbacks inside the inner wrapper each pass through Kedge if Kedge wraps the leaf clients instead.
- `kedge.Runner implements ai.Runner`: a copy of `ai.Agent` whose `_run_one_tool` asks the kernel `kedge_authorize_tool(name, args, labels)` before `t.call(args)` and journals through Kedge. This gives G3/G5/G8 for BAML tools, MCP tools included (since `ai.mcp` tools are ordinary `raw_tool`s).
- Tools wrapped with `ai.tools.raw_tool(name, desc, schema, handler = (args) -> kedge_call(name, args))` route execution into Python.

**What breaks:**

- *Streaming:* the stream binding calls the `@stream` companion and the client's `invoke_stream` directly, not the Runner (`FUNCTION_SPEC_STREAMING_DESIGN.md`). So `kedge.Client` must implement `StreamingClient` to cover it, and budget settlement happens at stream end.
- *Mediation is voluntary:* any BAML code that calls `baml.http.fetch`, a raw provider client, or `spawn`s its own work bypasses Kedge. This is N1 again, but inside BAML.
- *Labels (G4)* cannot follow values through the BAML heap without VM support. Kedge can only label at the boundary (what goes into a callback and what comes out).
- *Replay (G7) and resume (G8)* conflict with BAML's own durability. If PR #4956 lands, a snapshot resume replays from VM state, and a Kedge callback journal would see re-issued calls. They might match by identity (OK) or not (BAML falls back to at-least-once and Kedge must refuse). Two sources of truth for "what happened".
- *Host callbacks block snapshots* (PR #4956 known limit). So a Kedge-mediated BAML run cannot be snapshotted at a point where a Kedge callback is live. Kedge-in-BAML and BAML-durable are partly incompatible by design today.
- *Cost of a call per effect* across the FFI (protobuf encode/decode in `baml_bridge`) is small next to an LLM call, but not trivial for chatty tools.

**Feasibility: medium.** It is doable on today's canary with no BAML changes. But it depends on an unstable, canary-only API (BEP-81 controls, `FunctionSpec`, `ai.Runner` all changed in the last few months) and gives partial guarantees.

### E. The "right" integration point that does not exist yet: a pluggable `SysOps` provider

The design doc says it outright: "A journaling or replaying provider can be added as a third provider without changing the VM." If BoundaryML exposed a policy/journal hook at sys-op dispatch to embedders (today the bridge hard-codes `SysOps::native()`), Kedge's Rust kernel could sit at the single choke point of a BAML program. That would give complete mediation of *all* BAML IO (no N1 gap), budgets on every HTTP call, a journal of every effect, and replay by answering sys-ops from the journal. This is essentially their M2 effect journal with Kedge's policy in front. It needs BoundaryML's cooperation (a Rust-level extension API in `bridge_cffi` / `bex_project::new`). **Feasibility: low without a partnership, high technical payoff.** It is the concrete proposal to bring to BoundaryML for D6.

### Interop verdict

| Path | BAML gen | Guarantees delivered | Effort | Feasibility |
|---|---|---|---|---|
| A. HTTP gateway | both | G2/G6/G7 for LLM only | low | high, low value |
| B. v0 modular API adapter | v0 | G1–G9 for LLM calls and host-dispatched tools | low | **high, best near-term** |
| C. New-BAML spec adapter | new | Same as B, but only for single functions called from Python | low | high, partial coverage |
| D. BAML-side KedgeClient/Runner via host callbacks | new | G2/G3/G5/G6/G8 for LLM and tools inside BAML agents; no G4; conflicts with snapshots | medium | medium, unstable API |
| E. Pluggable SysOps provider | new | Everything, without N1, for BAML programs | needs BoundaryML | low without partnership |

---

## 5. Question 4: business

**How BoundaryML makes money.** The language and toolchain are free and Apache-2.0. Revenue is **Boundary Cloud** (formerly Boundary Studio): hosted traces, recordings, dashboards, alerts and SQL queries over spans (https://www.boundaryml.com/pricing, fetched 2026-12-02):

- Starter: $0/month, 1 GB ingest per month, 30-day retention, then $4/GB.
- Volume: $250/month billed annually, 5 GB, then $3/GB, paid retention beyond 30 days at $0.10/GB per 30 days.
- Seats and spans are unlimited. Billing is by ingested GB.
- SSO, SCIM, audit logs and "usage caps" are mostly "coming soon". BYO-cloud is an add-on. Early access, with a 60-day money-back guarantee.

CLI-side cloud work is active: `baml cloud` resource commands (PR #5779, BEP-086), `baml alerts` (PR #5510), dashboard CRUD (PR #5620). An open issue (#5444) shows customers already running about 300k spans/day.

Funding appears small: YC W23, about $500K across three rounds per CB Insights. Third-party data, unverified, and possibly stale. That implies a lean team betting on a language plus a hosted data plane.

**Where they are heading.** `documents/durable-cloud-architecture.md` (in PR #4956) proposes a **hosted durable execution control plane**: Postgres on Fly.io, executors on Fly or Modal, with "quotas, billing records", "spend limits before accepting unbounded work", metering of "proxied model/tool usage", and an open decision on "whether first-party model/tool calls should go through an effect proxy for idempotency, policy, secrets, and unified billing" (open decision 5). In other words, BoundaryML is considering exactly the enforcement-proxy position Kedge wants, as a *hosted* feature of its cloud.

**Complement or threat?**

- **Today: complement.** BAML has no policy layer (G3 attenuation, G4, G5), no hard budgets, and no durable journal. Kedge's value is orthogonal to SAP and typed prompts. A v0 modular-API adapter (path B) makes Kedge a natural "production safety layer for BAML functions" and does not compete with Boundary Cloud (traces), because Kedge's journal is local and policy-focused. Kedge could even emit spans into BAML's trace context to stay friendly.
- **Medium term: partial threat in both directions.**
  - BoundaryML sees *runtime ownership* as its moat (VM, sys-ops, snapshots, sandboxes, cloud executor). An external kernel that wants to own "every LLM call and tool call" competes for the same control point, especially if BEP-063 and the cloud effect proxy ship. They would likely see a Kedge-under-BAML integration (D/E) as a threat to their cloud's "policy, secrets and unified billing" story, and see paths A–C as harmless or helpful.
  - For Kedge, if BAML ships sandboxes plus durable execution with idempotency, then for teams that write agents *in BAML* BAML covers G1 (more strongly than Kedge), coarse G2/G3, and much of G6–G9. Kedge's remaining differentiators there would be G4 labels and G5 effect-bound approvals.
- **Positioning advice.** Target the Python-first agent developer who will not rewrite in a new language (BAML's "write it in BAML" stance excludes them). Treat BAML v0 users as a distribution channel via path B. Approach BoundaryML about a sys-op policy hook (path E) framed as "Kedge supplies the security policy (labels, approvals, attenuated capabilities) your sandbox and durable runtime don't plan to build". Avoid competing on SAP, typed prompts, observability or durable snapshots.

---

## 6. Sources

Repo (clone of `canary`, 2026-12-02):
- `README.md`, `CHANGELOG.md` (v0 branding, 0.226.3)
- `skills/baml-core/SKILL.md` (Running AI functions, Tracing, Debugging a recorded call, Concurrency)
- `baml_language/crates/baml_builtins2/baml_std/ai/runner.baml`, `journal.baml`, `turn.baml`, `spec.baml`, `timeouts.baml`
- `baml_language/crates/baml_builtins2/baml_std/ai/ns_tools/tools.baml`, `ns_mcp/mcp.baml`, `ns_clients/clients.baml`, `ns_errors/errors.baml`, `ns_events/events.baml`
- `baml_language/sdks/python/pyproject.toml`, `README.md`, `src/baml_bridge/_function_spec.py`
- `baml_language/sdk_tests/crates/python_pydantic2/function_calls/customizable/test_invocation.py`, `test_host_instrumentation.py`; `.../llm_functions/customizable/test_on_event.py`
- `baml_language/sdk_tests/fixtures/llm_functions/baml_src/ns_lorem/functions.baml` (scripted `ai.Client`)
- `baml_language/FUNCTION_SPEC_STREAMING_DESIGN.md`, `baml_language/RELEASING.md`, `baml_language/crates/bridge_cffi/src/lib_native.rs`, `bex_vm_types/src/meter.rs`, `btel_recorder/src/lib.rs`
- `fern/01-guide/05-baml-advanced/modular-api.mdx`, `client-registry.mdx`, `fern/03-reference/baml_client/ontick.mdx`
- `typescript2/app-website/components/home/roadmap.tsx`, `improve.tsx`, `content/baml.md`

GitHub:
- PR #4956 "Durable BAML functions" (draft, open, conflicting; branch `claude/baml-durable-migration-17068e`) and its docs `documents/durable-functions-design.md`, `durable-poc-contracts.md`, `durable-cloud-architecture.md`
- PR #5073 (cost from network spans, merged), #5778 (usage in `baml run`, open), #5495 (host-built client, Ruby; confirms Python `spec.call(client=)`), #5779 (`baml cloud`), #5510 (`baml alerts`), #5821
- Issues #1853 (runtime hooks, open since 2025-04), #1920 (MCP, open since 2025-05), #5444 (Studio query budgets)
- BEP-063 Sandboxes: https://beps.boundaryml.com/beps/63 (page is client-rendered; content taken from the website roadmap and mock in the repo)

Web: https://www.boundaryml.com/pricing; CB Insights / YC profile (funding, unverified).
