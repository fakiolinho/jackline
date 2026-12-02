# Competitor deep read: Nudge

**Repo:** https://github.com/NekomyaDev/nudge (shallow clone at HEAD `5c25b7e`, 2026-11-05)
**Read on:** 2026-12-02. Source was only read, never built or run.
**Self-description:** "A typed, replayable, budget-aware programming language for AI agents." It has a Rust compiler (`nudgec`), a Rust tree-walking interpreter plus a bytecode VM, and codegen to Python, TypeScript and WASM. The README shows v1.4.0.
**Paths below** are relative to the repo root.

---

## 0. TL;DR

Nudge is a **DSL and toolchain** whose main ideas are typed LLM calls, `uses` effect declarations, content-addressed JSONL traces ("NTF") with $0 replay, and a lot of developer tooling (evals, trace-diff, lint, LSP, learn, computer use, GUI).

It is **not an enforcement kernel**:

- Budgets are post-hoc counters. The native runtime does not enforce them at all.
- Effects are checked only at compile time.
- Tool permission is one name-glob allowlist held in an env var.
- There are no labels or data-flow controls and no approval primitive.
- The trace is written after each effect. There is no intent record, no hash chain and no version header.
- Resume re-executes the program and replays the recorded prefix. A crash between a side effect and its trace write therefore duplicates the side effect.

The one Kedge-grade idea is **identity-first replay** with loud `ReplayMismatch`, which is close in spirit to G7.

---

## 1. Project health and metadata

| Item | Finding |
|---|---|
| Stars / forks / watchers | 20 / 12 / 3 (GitHub API, 2026-12-02) |
| Created | 2026-07-16 |
| Last push / commit | 2026-11-05. Nothing in the roughly 4 weeks since. |
| Commits | About 692. Bursty: 70 commits on 2026-10-26 alone, about 25 a day in mid-October, then 2 to 10 a day in early November. |
| Contributors | `NekomyaDev` 238 + `nekomya` 8 (the same person). External humans: `jiangyuer018` (2 docs commits) and `ShravyaHegade` (1 Jupyter docs PR). The rest are bots (snyk, dependabot, pre-commit). |
| Issues / PRs | 193 issues and 84 PRs, **all opened by the owner**. Issues come in duplicated batches, for example #278 is identical to #289 and #277 to #288. They look auto-generated backlog items, not user demand. There are no outside bug reports. |
| License | **Apache-2.0 today** (`LICENSE`, `Cargo.toml`, `runtime/pyproject.toml`, `runtime/npm/package.json`). The history explains the reported "MIT vs Apache conflict": **MIT** at creation (`5912f09a`, 2026-07-16), then **"change license from MIT to Proprietary"** (`f89ffbd4`, 2026-08-21), then **Apache-2.0** (`bbcb801b`, 2026-09-26, "open-source the project"). The DEV launch post (Jul 29) still says MIT. Code obtained between Aug 21 and Sep 26 was nominally proprietary. |
| Launch / press | One DEV.to post by the author, "I got tired of parsing LLM output by hand, so I wrote a programming language for agents" (Jul 29), with 0 comments. I found no HN thread and no third-party coverage. |
| Docs | Very extensive: README in 9 languages, `docs/design.md` (707 lines), the frozen `docs/ntf-spec.md`, conformance corpus, 140 `nudgec learn` lessons, VS Code extension, Snap, Docker, winget. The docs include self-audits (`docs/audit-*.md`) whose header points to a path containing "ZCode-AI-Calisma-Alani", i.e. an AI coding workspace. The output is very likely heavily AI-assisted. |
| Scope sprawl | About 116k lines across Rust, Python and TS. The single largest file is a native GUI renderer (`crates/nudge-runtime/src/ui_window.rs`, 20.7k lines). There are also browser automation, computer use, OAuth device flow, an in-memory KV with WAL, and a self-hosted indexer written in `.ndg`. The agent-safety core is a small part of this. |
| Docs vs code drift | Material. Several headline claims are not backed by the code (see G2 and the parallelism notes). Behaviour differs across the three runtimes (native, Python, TS). |

**Verdict on health:** a one-person project with high output and no visible user base. Development appears paused since Nov 5. It is well documented and very broad, and its claims run ahead of its code.

---

## 2. Guarantee by guarantee (Kedge G1–G9)

### G1: Complete mediation
- **What Nudge does.** The language owns the call sites. `llm"""..."""`, `tool`, `decide{}`, `computer.*`, `browser.*`, `workspace.*` and `proc.*` are language constructs that lower to runtime functions: `rt.llm_call` and `rt.tool_stub` in Python, and `nudge_runtime::trace::llm_call` and `Interpreter::eval_mcp_tool` natively. A pure `.ndg` program therefore has no other way to reach the world. This mediation comes from the language itself, not from library discipline, which is an advantage over a library.
- **Strength.** Within `.ndg` source it is structural and fairly strong. There is no fixed check pipeline, though: there is no single choke point that runs capability, policy, budget, approval and journal in that order. Each effect kind does its own subset of checks. The native LLM path checks cancellation and replay, then calls the provider. It does no budget check and no grant check (grants cover tools only).
- **Limitations.** The generated Python is ordinary Python (`crates/nudgec/src/codegen.rs:1-40`). Anyone embedding it, or editing the "do not edit" output, can call providers directly. That is the same N1 caveat Kedge has. The `python()` and `mcp()` escape hatches are stubs that raise `NotImplementedError` (`runtime/nudge_runtime/__init__.py:755-764`).

### G2: Hard, hierarchical budgets
**This is the weakest area relative to the marketing.** The README promises that "Budget is a hard contract enforced by compiler and runtime."

- **Compile time (`crates/nudgec/src/cost.rs`, `check.rs:3973-4010`, E0502).**
  - The static "worst case" counts LLM call sites at a **flat $0.001 per call** (`cost.rs:15`, `FAKE_CALL_COST`), multiplied by `retry`. It ignores real model prices, prompt size and `max_tokens`.
  - The bodies of `for` loops are counted once, not times the iteration count (`cost.rs:41-46`).
  - Calls inside `par map` are only flagged as "dynamic".
  - E0502 fires only when a function declares an optional `costs < X USD` bound. It is a heuristic lint, not a bound.
- **Native runtime (Rust; the default for `nudgec run` and standalone binaries).**
  - `task::budget_reserve` and `task::budget_charge` exist (`crates/nudge-runtime/src/task.rs:449-516`), but **outside tests nothing calls them**. A repo-wide grep finds them only in `task.rs` tests and `interpreter.rs:8359+` tests.
  - The per-call `budget_usd` is passed into `provider::LlmRequest` and **never read by any provider** (`provider/mod.rs:33`; no other use).
  - Result: in the native runtime, `NUDGE_BUDGET` and the `budget: 0.03 USD` clauses do nothing. The `max_tokens` value is hard-coded to 4096 in the Claude provider (`provider/claude.rs:37`).
- **Python runtime (`runtime/nudge_runtime/__init__.py:1519-1680, 2392-2455`).**
  - Before each call, `_budget_precheck()` refuses only if `spent >= limit`, i.e. after the budget is already gone.
  - When a call site declares `budget=`, the runtime reserves the **remaining declared site budget**, not a worst case computed from tokens or `max_tokens`. That reservation is released after the call (`_complete_reserved`, around line 2436).
  - The actual cost is charged **after** the call (`_budget_charge`). If a call costs more than its declared budget, `BudgetExceeded` is raised **after the money was spent**.
  - Call sites without `budget=` are not reserved. Concurrent `par` branches can each pass the precheck and overshoot.
  - There is one good fail-closed rule. If a hard budget is set and the model has no pricing entry, the call is refused unless `NUDGE_BUDGET_ALLOW_UNKNOWN=1` (line 1542).
  - `_budget_reserve` is defined twice, identically (lines 1565 and 1594), which suggests copy-paste.
- **TypeScript runtime (`runtime/nudge_runtime.ts:184-202, 520-576`).** Charges are post-hoc. For **real providers it records `cost_usd: 0` and charges a flat `FAKE_CALL_COST` ($0.001)** whatever the tokens. Token counts are written as strings, which breaks its own NTF spec.
- **Dimensions.** USD only (E0501 rejects other units, `check.rs:1737`). There are no token, step, wall-clock or context budgets. Loop iterations are capped (`NUDGE_MAX_LOOP_ITERATIONS`) and child processes have timeouts.
- **Hierarchy.** There is one global counter per process (`BUDGET_TRACKER` / `_BUDGET_STATE`) and no sub-run slices. Task cancellation releases reservations, but only in native, where reservations never happen.
- **Across resume.** Replayed calls are not charged, and the counter lives in process memory. Budget state is not journaled, so a resumed run starts with a **fresh** budget.
- **Tools.** There is a `cost_hint` in the design doc, but tools are not charged anywhere.
- **Strength.** Advisory or post-hoc in Python, effectively decorative in TS, and **absent in native**.

### G3: Least-privilege tools (capabilities)
- **What Nudge does.**
  - `NUDGE_TOOL_GRANTS` is an env-var JSON object mapping keys (`server/tool`, `server/*`, `tool`, `*`) to fnmatch globs over **tool names**. The most specific key wins.
  - Code: `crates/nudge-runtime/src/grants.rs:1-36, 269`; `runtime/nudge_runtime/__init__.py:605-670`; design text in `docs/design.md` §8.1.
  - Denials are traced with `outcome: "denied"` in Python (native returns an error and writes no record).
- **Other per-effect gates.**
  - `NUDGE_PROCESS_GRANTS` for `proc.*`, denied by default.
  - `computer.*` takes `allow: [app]` and a `NUDGE_COMPUTER_KILL` kill switch.
  - Browser has an allowlist.
  - The workspace has root confinement, and deletion needs a separate `WorkspaceDelete` effect. That split is a nice idea.
  - `Auth(account)` scoping.
- **Strength.** Enforced at runtime, but coarse.
- **Limitations.**
  - **Fail-open by default:** with no env var set, every tool is allowed (`grants.rs:31`).
  - Rules match names only. There are **no argument constraints** (one account, one directory), use counts, time windows or attenuation.
  - Policy is process-global. There are no unforgeable handles and no sub-agent subsetting.
  - Widening needs no human.
  - **No MCP pinning:** the tool list is never hashed. `tools/list` is just a helper (`mcp.rs:551`), and a server can change a tool's description or schema silently.
  - The `uses Tool` effect is one coarse bit for all tools.

### G4: Data-flow policy (labels)
- **What Nudge does.** Nothing at the kernel level. There is no taint, label, provenance or declassification anywhere in the compiler or runtimes (grep for taint/untrusted/provenance/declassify finds only tutorial text).
- **Closest things:**
  - Trace **redaction** of secrets and PII at a single choke point (`crates/nudge-runtime/src/redact.rs`, `TraceWriter::emit`). This protects the log, not the flow of data.
  - `NUDGE_GUARD=pii` output masking in Python and TS.
  - A `learn` lesson (`learn_part3.rs:373-415`) that recommends using a `decide{}` classifier to detect injection. That is the model-dependent defense Kedge's research rejects.
  - `gen.injection()` fuzz corpus for property tests (`__init__.py` around line 2620). This is useful for testing, but it is not a control.
- **Strength.** None.

### G5: Approvals bound to the exact action
- **What Nudge does.** No approval primitive. `examples/approval-station/main.ndg` builds an approval UI out of `view`, `agent` and `state`. The approve button just sets `state.status = "approved"`. Nothing binds that to an effect digest, nothing gates execution, and **the reviewer sees an LLM-generated `summary`/`risk` of the request** (the `analyze()` function). That is exactly the forged-narration pattern G5 is designed to stop.
- **Adjacent:**
  - `decide{} ... route { auto: ... when confidence > 0.8, review: escalate(d) otherwise }` gives confidence-gated routing to "review". Escalation is user code.
  - Computer use has "dispatch receipts" (`action_sent: sent / not_sent / unknown`) and stale-state refusal. These are good ideas for in-doubt handling of UI actions (see §3).
- **Strength.** None.

### G6: Write-ahead, tamper-evident journal
- **What Nudge does.** It writes NTF v1 JSONL with gapless `seq` and a content-addressed `request_hash` per effect (`docs/ntf-spec.md`).
- **Write ordering.** Records are written **after** the effect completes:
  - native: `trace.rs:887-985` ("live call — recorded after the fact"); tool path `interpreter.rs:3191-3222`;
  - Python: `tool_stub` and `llm_call`.
  There is **no intent record**.
- **Durability.**
  - Native uses a `BufWriter`. LLM calls flush, tool calls do not.
  - Python opens and appends per record with no fsync (`__init__.py:820-845`).
  - On reopening a trace over 1 MB, Python *estimates* `seq` as `size // 80`, so the gapless-seq property breaks on resume of large traces.
- **Tamper evidence.** None: no hash chain and no signatures.
- **Versions.** The trace records no code, policy, price-table or runtime version.
- **Backends.** JSONL files only. The "WAL" in the README refers to the in-memory KV store (`mem_store.rs`), not the effect log. Agent `state` checkpoints are separate JSON files written atomically with temp, fsync and rename (`AgentState`, `__init__.py:1684+`).
- **Strength.** Good as an audit and replay log. It is not a write-ahead journal, and it is not tamper-evident.

### G7: Faithful replay
**Nudge's strongest area, and close to Kedge's design.**

- **Matching.** `NUDGE_REPLAY=<trace>` serves recorded outputs. Matching is **identity-first by `request_hash`** (sha256 of canonical JSON):
  - LLM: prompt + model + schema + params + images;
  - tool: server + tool + arguments;
  - also decision and computer records.

  Each call takes the first *unconsumed* record with the same hash. Completion order therefore does not matter for `par`.
- **Divergence.** Fails loudly. A changed call while unconsumed records remain raises `ReplayMismatch: replay signature mismatch`. Exhaustion raises "more calls than the trace holds". Traces without hashes are rejected unless `NUDGE_REPLAY_ALLOW_UNHASHED=1` (`trace.rs:640-810`; `__init__.py:1028-1060, 461-490`). Replay never calls a live provider (`trace.rs:9-12`). TS additionally checks replayed output against the declared schema.
- **Modes.** `NUDGE_REPLAY_MODE=llm` gives hybrid replay: LLM from the trace, tools live.
- **Computer drift.** `NUDGE_COMPUTER_DRIFT=1` re-observes the live screen and diffs it, without acting.
- **Offline and CI.** There is a replay-only WASM build (about 526 KB) and a replay-only standalone binary (about 832 KB). `nudgec trace-diff --fail-on-regression` gates CI.
- **Limitations versus G7.**
  - Identity is the payload hash only, with no task path or sequence number. Two identical calls are interchangeable, which is fine for pure replay but weak for audit.
  - There is no cut-point replay (replay to record N, then go live or mocked), except implicitly through resume.
  - Native `par` evaluates sequentially (see parallelism below), so native replay never faces real concurrency.
  - Unchanged LLM calls replay correctly even when temperature differs, because `params` is hard-coded to `{"temperature": 0}` in the hash (`trace.rs:955`). Temperature is therefore not part of identity.

### G8: Safe resume
- **What Nudge does.**
  - `nudgec resume <run_id>` (`crates/nudgec/src/main.rs:1905-1942`) re-runs the **generated Python** program with `NUDGE_REPLAY=<trace>` and `NUDGE_RESUME=1`. Recorded calls are served from the trace. When the prefix runs out, calls go live and append to the same trace. Agent `state` writes from the replayed prefix are suppressed, and a resume that ends with fewer writes than recorded fails loudly (`AgentState`, `__init__.py:1684-1830`).
  - The native runtime has no resume.
- **The resume command defaults to the fake provider.** It sets `NUDGE_PROVIDER=fake` and `NUDGE_ALLOW_FAKE_RESUME=1` unless they are already set (`main.rs:1929-1934`). A resumed run can therefore "complete" against the fake provider without warning.
- **Effect classes.** None in practice. `tool { side_effects: none | writes_external }` is parsed (`parser.rs:2273`), and `docs/design.md:352-361` says it "drives replay policy", but **no compiler or runtime code reads it**. There are no idempotency keys and no in-doubt state.
- **Irreversible effects (ACRFence scenario).** Because the tool record is written only after the tool returns, a crash after `send_email` or `charge` runs but before the record is appended means resume finds no record and **runs the tool again live**. The LLM decision before it is replayed from the trace if its record was written, which is good. But if the crash happened between the LLM response and its trace write, the model is re-asked and may produce different arguments.
- **Strength.** A best-effort "replay prefix, then continue" mechanism. It gives no protection against duplicate side effects.

### G9: Code changes don't silently corrupt in-flight runs
- **What Nudge does.** Implicit only:
  - `request_hash` mismatch raises `ReplayMismatch` if a changed program issues a different call.
  - `AgentState` write-count divergence fails at exit.
  - `require_runtime()` checks compiler and runtime version compatibility (`__init__.py:148`).
  - The trace has no code, policy or price version, so there is no strict-versus-lenient mode and no report of unmatched effects.
- **Strength.** Partial, by accident of content-addressing. In practice this catches many skew cases (any changed prompt or argument). It does not catch logic changes that keep calls identical but change what happens between them.

### Parallelism (relevant to G1, G2 and G7)
- **Python.** `par_map` and `par_all` use real thread pools. `par_race` returns the first *successful* branch. Losers are cancelled best-effort, and "a call already in flight keeps its spend" (`__init__.py:2547-2610`).
- **Native interpreter.** `ParMap` and `ParAll` are **sequential for-loops** (`interpreter.rs:2370-2426`). `ParRace` **evaluates only arm 0** and marks the other arms cancelled without running them (`interpreter.rs:2427-2455`). If arm 0 fails, its error is returned and no other arm is tried. That contradicts the README's "par race automatically cancels losing branches" and the Python semantics.
- **"Compile-time race safety".** The design doc says the E0402 shared-state check and parallel state writes "remain deferred" (`docs/design.md` §7).

### Typed LLM calls (no direct G counterpart)
- Schema types are compiled into JSON Schema. Output is validated, with a `retry: N with repair` loop that sends validation errors back to the model.
- `stream let` validates incrementally and aborts early on an impossible prefix (`_PrefixValidator`).
- Repair rounds share the call-site budget, plus `NUDGE_REPAIR_BUDGET`.
- Natively, the structured answer is just fenced-JSON parsing (`trace.rs:870-882`), with no schema validation on the native path that I could see.

---

## 3. What Nudge has that Kedge's spec doesn't cover, and what to borrow

1. **An open, frozen trace format with a conformance suite** (NTF v1: `docs/ntf-spec.md`, `conformance/`, `nudgec trace-check`), plus bridges that convert LangChain, LangGraph, CrewAI and LlamaIndex runs into it (`bridges/`).
   **Borrow:** publish Kedge's journal schema as a versioned open spec with a validator and a conformance corpus from day one. Consider an **NTF export** (and maybe import) so Kedge journals can be read by Nudge's `trace-diff` and `trace-view`, and vice versa. This is cheap interop and an adoption hook.
2. **Content-addressed `request_hash` with documented canonicalisation**: sorted keys, compact separators, sha256, byte-parity fixtures across Rust, Python and TS (`trace.rs:105-260` tests `request_hash_matches_python_reference_fixtures`).
   **Borrow:** Kedge's payload digest should ship the same kind of cross-language golden fixtures. That will be needed when the TS binding arrives.
3. **Agent CI tooling around traces:**
   - `trace-diff --fail-on-regression`: cost, tokens, outcome and call-count deltas;
   - `eval --dataset --min-accuracy` with `compare`;
   - `explain`, `trace-view` (local web UI), `trace-html` (static report);
   - `policy-sweep` (replay recorded decision distributions under new thresholds at $0);
   - a GitHub Action (`action.yml`).

   **Borrow:** `kedge diff` and `kedge explain` over journals, and a GitHub Action that replays the journals committed to a repo with network blocked. Policy-sweep is especially relevant: **replaying a recorded journal under a changed Kedge policy** ("would this policy have refused anything?") is a natural, cheap and distinctive feature for G4 and G5 policies.
4. **Hybrid replay mode** (`NUDGE_REPLAY_MODE=llm`: LLM from the trace, tools live) and **drift evidence** for computer use (re-observe live, diff, never act).
   **Borrow:** add "replay LLM, live read-only tools" as a named mode next to G7 cut-point replay.
5. **Fail-closed unknown pricing.** With a hard budget set, refuse any model missing from the price table unless explicitly opted in (`__init__.py:1538-1547`).
   **Borrow verbatim** into G2's "Depends on" section. Kedge already records the price-table version. Add "unknown price means refusal under a money budget."
6. **Repair budget.** A separate cumulative cap on schema-repair rounds (`NUDGE_REPAIR_BUDGET`), and repair rounds sharing the call site's budget.
   **Borrow:** a budget sub-dimension or tag for retries and repairs, so "fix it" loops can't outspend the work. This fits Kedge's §6 note that retries count against the budget.
7. **Dispatch receipts for in-doubt actions.** Computer actions return `action_sent ∈ {sent, not_sent, unknown}`, with "only `not_sent` is safe to retry", and partial effects report `unknown` (changelog v1.2.1).
   **Borrow:** standardise a tool-result tri-state for G8 reconciliation. A tool adapter that can say "definitely not sent" lets the kernel safely retry an `irreversible` effect without a human.
8. **Stale-state refusal.** An action is refused if the observed `state_id` it was decided on is stale. This is optimistic concurrency for UI actions.
   **Borrow** as an optional precondition on capabilities: "valid only if resource version == X".
9. **Separate authority for destructive operations** (`Workspace` vs `WorkspaceDelete`, `Process` grants that pass the command and argv separately with no shell).
   **Borrow:** ship Kedge's built-in filesystem and process capabilities with delete split from write by default. Argv-only process capabilities are good attenuation examples.
10. **Trace redaction at one choke point, with the replay hash computed before redaction** (`redact.rs`; README "Privacy & Trace Redaction").
    **Borrow:** G6 should say how secrets are kept out of the journal while digests still match. Nudge hashes the pre-redaction payload, so masked journals still replay. Kedge has to pick an answer: digest before redaction, and store secret-labelled values encrypted or by reference.
11. **Static cost estimation and lint** (`nudgec cost`, `lint` W0001 "uncapped budget" with auto-fix). Nudge's numbers are fake, but the developer experience idea is sound.
    **Borrow:** a Kedge linter that flags unbudgeted runs, unmediated calls (already N1) and tools still at the default `irreversible`.
12. **Typed decisions** (`decide{}` with batched classification, confidence and route-by-threshold) and **typed structured output with streaming early-abort**. These sit outside Kedge's scope (N2, correctness). They are a reminder that the host-facing API needs a structured-output story that sits well on top of Kedge, for example via BAML or Pydantic.
13. **Expose agent functions as MCP tools** (`nudgec mcp`) and A2A agent cards. Kedge could expose a governed run as an MCP server, with every inbound call mediated. That is a later feature.

---

## 4. What Kedge promises that Nudge provably doesn't

| Kedge | Nudge reality (evidence) |
|---|---|
| G1 fixed check order: capability, policy, budget, approval, journal, execute | No unified pipeline. Each effect kind does its own subset. The native LLM path does no budget or grant check (`trace.rs:887-985`). |
| G2 pre-flight worst-case reservation (input tokens + `max_tokens`, priced) | Python reserves only the declared site budget, if one is set. Costs are charged after the call, and over-budget is detected after spending. **Native: no runtime budget enforcement at all** (`budget_reserve` and `budget_charge` are only called from tests; `budget_usd` is never read by providers). TS charges a flat $0.001 for real calls. |
| G2 multi-dimensional (tokens, USD, time, steps, context) | USD only (E0501). |
| G2 hierarchical sub-run slices | One process-global counter. |
| G2 budgets survive resume | The counter is in memory and replayed calls aren't charged, so the budget resets on resume. |
| G2 context-growth cap / tool-output size cap | None. |
| G3 unforgeable capabilities, attenuation by argument, count or time; sub-run subsets; widening needs approval | Name-glob allowlist in one env var, **fail-open when unset** (`grants.rs:31`). No argument constraints, no handles, no subsetting. |
| G3 MCP tool-list pinning and hashing; re-grant on change | None. |
| G4 labels, propagation through LLM output, per-argument policy, explicit declassification | None. |
| G5 approvals bound to effect digest, kernel-rendered, single-use, expiring, rate-limited, journaled | No approval primitive. The example approval UI shows an **LLM-written summary** and is not bound to anything. |
| G6 intent written before execution | Records are written after execution. Python has no fsync; native tool records aren't flushed. |
| G6 hash-chained, tamper-evident | No chain or signature. |
| G6 code, policy, price and library versions in the journal | None in the trace. |
| G6 pluggable durable backends (SQLite, Temporal) | JSONL only. |
| G7 call identity = task path + sequence | Payload hash only. Identical calls are interchangeable. |
| G7 cut-point replay | Not as a feature (only resume's "prefix then live"). |
| G8 effect classes, defaulting to irreversible | `side_effects:` is parsed but ignored. In effect every tool is "run again". |
| G8 idempotency keys from call identity | None. |
| G8 in-doubt state and reconciliation for irreversible effects | None. A crash after the effect but before the record leads to **re-execution on resume**. |
| G8 never re-ask the model after its decision acted | Only if the LLM record reached disk. Otherwise the model is re-asked (ACRFence-vulnerable). |
| G9 strict refusal on code or policy skew; lenient mode with a report | Implicit hash mismatch only. No version check on resume. |
| Resume against the real world | `nudgec resume` defaults to the **fake provider** with `NUDGE_ALLOW_FAKE_RESUME=1` (`main.rs:1929-1934`). |
| Security that does not depend on the model resisting injection | Nudge's injection advice is to classify with `decide{}` (a model-dependent detector, `learn_part3.rs:373-415`). |

---

## 5. Interoperate or compete?

- **Positioning overlap.** Both pitch "budget-aware, replayable, typed, permission-checked agents". On a landing page they look like direct competitors, and a prospect could see Nudge as already "doing Kedge". Kedge's material should draw the line explicitly: **declared and counted versus enforced and journaled.**
- **Architecturally, they are complementary.** Nudge's value is the *front end*: syntax, typed calls, effect declarations, codegen and developer tooling. Kedge is explicitly a *kernel* with no language front end in v1 (§6, "a Kedge syntax or language front end" deferred). Nudge's codegen funnels every effect through a handful of runtime functions: `rt.llm_call`, `rt.llm_stream`, `rt.tool_stub`, `rt.decide`, `rt.computer*`, `rt.par_*`, `rt.AgentState`. **A `nudge_runtime`-compatible shim backed by Kedge** is therefore very feasible:
  - Replace `nudge_runtime` with a module exposing the same functions that routes each call to `run.llm(...)` / `run.tool(...)`.
  - The `.py` produced by `nudgec build` would then run under Kedge's budgets, capabilities, labels, approvals and journal, unchanged.
  - Nudge's `uses` effect set (stored on `wrapper.__nudge_effects__`) could seed Kedge grants. A function declared without `Tool` gets no tool capabilities.
  - `par_map` and `par_all` map onto Kedge task paths, giving proper call identities.
  - Kedge can emit NTF alongside its own journal so Nudge's trace-diff, trace-view and eval tools keep working.
- **Caveats.**
  - The generated code and runtime contract are not a stable, documented ABI. The runtime is a 5.3k-line single module that the generated code calls by private-ish names, and the API has churned weekly.
  - The license is now Apache-2.0, which is compatible. Given the MIT, then proprietary, then Apache history, pin to a post-2026-09-26 commit.
  - Nudge's `side_effects:` field could map to Kedge effect classes (`none` → `read_only`, `writes_external` → `irreversible`). This is an easy win for both.
- **Answer to open decision D6.** Treat Nudge like BAML: a **possible front end that Kedge sits underneath**, not a peer kernel. Commercially it is a small rival in mindshare only. It has no visible users, one maintainer, and has been dormant since Nov 5. It is not worth building a dedicated integration now. A short "Kedge as a Nudge runtime" proof of concept could make a compelling demo later: "your Nudge program, now with real budgets and no double charges."

---

## 6. Project health (answer to Q4)

- **One-person project:** yes. 246 of about 250 human commits are by the owner, and the only external contributions are 3 small docs or examples PRs.
- **Active:** bursty and now quiet. The last commit was 2026-11-05, nearly 4 weeks before this read, after a roughly 3.5-month sprint (July to early November). The issue tracker contains only self-filed, batch-generated items, all closed.
- **Documented:** extremely so, even over-documented (9 READMEs, 140 lessons, a spec, roadmaps). There are noticeable doc-versus-code gaps: native budgets, native `par`, `side_effects` replay policy, and "compile-time race safety".
- **Used:** no evidence. 20 stars, 12 forks (likely drive-by), no dependents found, one DEV post with 0 comments, no HN traction found.
- **Quality signals:**
  - Many tests, a conformance corpus and self-audits.
  - Real bugs found during this read:
    - native `par race` runs only the first arm;
    - native budgets are unenforced;
    - TS charges a flat cost for real providers and writes string token counts, breaking its own spec;
    - duplicated `_budget_reserve` in Python;
    - Python estimates `seq` as `size // 80` on traces over 1 MB.
  - Strong signs of AI-generated breadth. Robustness matches the depth of the test fixtures, not production use.

## Sources
- Repo: https://github.com/NekomyaDev/nudge (README, `docs/`, `crates/`, `runtime/`)
- License history: GitHub commits `5912f09a` (MIT), `f89ffbd4` (MIT → Proprietary), `bbcb801b` (→ Apache-2.0)
- Launch post: [DEV Community, "I got tired of parsing LLM output by hand, so I wrote a programming language for agents"](https://dev.to/nekomyadev/i-got-tired-of-parsing-llm-output-by-hand-so-i-wrote-a-programming-language-for-agents-1a9g)
- GitHub REST API (stars, contributors, issues, releases), queried 2026-12-02
