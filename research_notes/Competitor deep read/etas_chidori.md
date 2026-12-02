# Competitor deep read: ETAS and Chidori

**Date:** 2026-12-02
**Read against:** `docs/spec/guarantees.md` (Kedge guarantees G1–G9, non-guarantees N1–N8)
**Method:** Full read of the ETAS paper (arXiv 2607.17780v2, HTML). Read-only shallow clones (nothing built or run) of:

- ETAS: `etas-project/etas`, `etas-core`, `etas-interpreter`, `etas-frontend`, `etas-edk` (scratchpad `etas-src/`). HEAD of each is dated 2026-12-02.
- Chidori: `ThousandBirdsInc/chidori` (scratchpad `chidori-src/`). HEAD `d42faf7`, dated 2026-11-15.

File paths below are relative to those clones. "Paper §x" means the ETAS paper. Where I only read the code and did not run it, I say so.

---

## Part 1. ETAS

### 1.1 What it is

- **Paper:** "ETAS: An Effect-Typed Language for Agent Systems", Tan, Wang, Zhang, Li, Shen (HKUST). v1 2026-07-20, v2 2026-11-14. cs.PL preprint. No venue is stated.
- **Code:** the paper doesn't link to code, but a public GitHub org `etas-project` exists. `etas/CITATION.cff` cites this paper, so it is the same project. There are six repos: language/CLI, core/host, interpreter, frontend, the EDK integration packages, and IDE/LSP. License is MIT or Apache-2.0.
- **Size and activity:** about 837k lines of Rust across the repos, plus about 1,650 `.es` files. The CLI crate is at version `0.28.11` (`etas/crates/etas_cli/Cargo.toml`). Commits were landing on the day of this read.
- **Maturity:** essentially **one contributor** (`hrtan99`, the first author; roughly 1,800 commits across the four main repos). 6 stars, 1 fork, **no GitHub releases**. The README says: *"Experimental research prototype. Syntax and APIs may change; not production-ready."*
- **The code is far ahead of the paper.** The paper describes a core calculus and a prototype. The repos also contain budgets, trust types (`Untrusted`/`Secret`/`Sanitized`), approval evidence, sandboxing, checkpoints, storage receipts and reconciliation. Most of the overlap with Kedge is in the code and design docs, not in the paper.

### 1.2 The effect type system (paper §3–4)

- **Surface constructs:** `tool`, `agent` (a model harness plus an `@tools([...])` allowlist and a structured output type), `flow`, `effect`/`action` (typed interfaces for mediated external operations), `handler`/`handle ... with` (scoped interpretation), and `spec` (contracts). Paper §1.2 (S1–S6), Fig. 3.
- **Two kinds of effect fact per callable** (paper §3.1, Fig. 4). A function type is `τ1 → τ2 ! ε ▷ A`, where:
  - `ε` is the **escaping-effect row**: the set of unhandled operations that can reach the caller;
  - `A` is the **effect request summary**: a regular expression over operation names that records *every* request in order, **including ones a local handler intercepts**.
- **The key idea is "persistent request summaries"** (paper S4, §6.4). In normal algebraic-effect languages (Koka, Eff, Frank), handling an operation removes it from the interface. ETAS removes it from `ε` but keeps it in `A`. So a dry-run handler can't hide a forbidden `Repo.apply` from a contract.
- **Specs** (paper §4.3). There are three kinds:
  - type specs, on polymorphic instantiation;
  - callable specs, which bound signatures and rows;
  - **trace specs**, which give the permitted request words: `+op` (allow), `-op` (deny), `G >> A` (G must come before A), plus `;`, `⊔`, `∩`, `*`, `∥` and `pref`. The example is `spec ApprovedApply = Approval.request >> Repo.apply`.
- **How it is checked** (paper §4.4). Each trace spec P is compiled to a deterministic finite automaton (DFA) built from left quotients. The checker runs a product of the summary A with that DFA, an abstract interpretation over sets of monitor states (a Galois connection). There are three outcomes:
  - all reachable states accepting: **Proved**, and the residual set R = ∅;
  - all rejecting: **Rejected** at compile time;
  - mixed: a **Residual** runtime monitor, R = {M}.
- **Runtime** (paper §5.2). Every `perform` is checked by every active monitor *before* a handler is chosen or the host dispatches it. A host commit additionally needs `op ∈ ε_b` and a trusted host predicate `grant(op(v̄), t)` over the concrete arguments and history. The event trace records request, handled, commit and denial events separately, and is append-only.

### 1.3 What "trace-spec safety" means and what is proven (paper §6, App. A)

These results hold under four assumptions: a well-formed signature, well-formed contracts, **complete host mediation**, and a typed host relation.

- **Thm 1–2:** preservation and progress (ordinary type safety, on an erased relation).
- **Thm 3** (effect and request soundness): for every finite run, `reqs(t) ∈ Pref(L⟦A⟧)` and `commits(t) ⊆ ε`. In words, what the program actually requests stays within its summary, and host commits stay within its escaping row.
- **Lemma 4–5:** the monitor recognises exactly L⟦P⟧, and a successful abstract check implies every prefix of A is accepted.
- **Thm 6** (trace-spec safety): every finite execution satisfies `reqs(t) ∈ L⟦P⟧`, whether the spec was discharged statically or by a residual monitor. A statically discharged monitor can be removed without changing successful executions.
- **Thm 7** (handler transparency): every handled event has an adjacent request event. Handlers can't create commits without passing the monitor, row and grant checks.

**What this does *not* cover:**

- Traces are over **operation symbols only** (`reqs(t) ∈ ℰ*`). Arguments and data provenance are not part of the proven property. Argument checks live in the trusted, opaque `grant` predicate.
- There are **no theorems** about budgets, information flow, approvals being bound to content, durability or replay.
- The proofs are pen-and-paper sketches; nothing is mechanised. Appendix C validates the monitor construction against an independent Python model: 384 contracts, 419,712 word comparisons, all agreeing.

### 1.4 The optimizer and the "67.8% fewer input tokens" (paper §7.2, §8.2.3)

- **Local execution (O0–O3):** typed-HIR rewrites (HIR is the compiler's high-level intermediate representation), driven by a survey of 17 agent repos that found 2,801 candidates in 30 families. Examples are hoisting invariant retry payloads, fusing history scans, copy removal and serialization fusion. Result: −23.2% execution time on **26 synthetic workflows** with a scripted local host, so no model or network is involved.
- **Token passes P1–P4** (paper §7.2.3):
  - P1 compacts model history;
  - P2 restricts the tool catalog to workflow-relevant tools;
  - P3 projects observations to the fields that are needed;
  - P4 slices source context to task-relevant dependencies.
- **How the 67.8% was measured** (Table 4):
  - **12 synthetic two-stage workflows** of 80–144 lines with 8–19 typed tools;
  - one model (`MiniMax-M3.1-Flash`);
  - 72 executions and 147 model calls in total;
  - the figure is input tokens over executions that were correct under *both* configurations;
  - per pass: P3 −31.4%, P2 −16.7%, P1 −12.3%, P4 −7.1%; all combined −67.8%;
  - 5 of the 72 executions failed the oracle.
- **Caveats:**
  - The baseline P0 is "full context" in synthetic programs written to contain redundancy, so the size of the gain largely reflects how the baseline was built.
  - The repo's own docs say P3 is **policy-changing, not semantics-preserving**: *"intentionally not presented as a semantics-preserving rewrite"* (`etas-frontend/docs/architect/hir-agent-optimization.md` §~231).
  - The repo's own live evaluation of the P3 context-budget mode measured **−4.46%** prompt tokens on 10 probes (`etas-interpreter/docs/optimization-pattern-benchmarks.md`).
  - Treat 67.8% as an upper bound for workflows built to have redundancy, not a general result.
- **Why it works:** the compiler knows statically which tools an agent can call, which result fields are used downstream, and which code is relevant. It prunes the tool schemas and observation fields it serialises into prompts. This needs whole-program typed knowledge, which a Python library can only approximate.

### 1.5 Runtime enforcement vs static checks

Static checks (`etas/docs/design/14-safety-analysis-static-dynamic.md` §4.1) reject:

- an effect-row bound that is too narrow;
- a model-callable `tool` that hides high-impact effects;
- a host binding with no effect metadata;
- definite allow or deny violations;
- a cycle in the trace dependencies;
- **an unbounded non-deterministic loop without `@limits(...)`**;
- **`Untrusted<T>` flowing into `Prompt.system`**;
- unsafe delegation or capture.

Dynamic checks (§4.2) cover:

- concrete paths, URLs and tenants checked against action patterns;
- **approval scope, checked by "concrete input hash, actor, decision, and freshness"**;
- resource limits;
- whether a tool the model requests is in `@tools`;
- structured-output validation;
- handler dispatch;
- redacting secrets in exported traces.

There are three modes: Strict (reject anything that can't be proven statically), Normal (residual check) and Audit (warn, enforce and retain evidence).

**Authority model** (`etas-core/docs/architect/etas-host-design.md` §10–11). Source-level capabilities were *removed* from the language. Authority comes from host grants in an `AuthorityContext` (grants, approvals, sandbox, policy), derived from deployment manifests. Sandbox defaults are deny-by-default for filesystem, network, command and secret access, with handle-relative path confinement.

### 1.6 Budgets

The design is `@limits([Tokens(n), ContextTokens(n), Cost(usd), WallTime, Iterations, Attempts, Concurrency])` (`etas/docs/design/04-flows-human-gates-and-protocols.md`). Its semantics:

- scopes are conjunctive;
- children keep the parent's accounts;
- retries and `?` don't refund;
- exhaustion cancels the scope and raises `Error<BudgetExceeded>`;
- *"Suspension/checkpoint restoration preserves remaining budgets"*.

The compiler **rejects unbounded model loops that have no limits**, which Kedge can't do statically.

Implementation (`etas-core/crates/etas_host/src/context/budget/execution.rs`) is a reservation ledger: reserved plus consumed tokens and cost, with nested accounts using the minimum limit. In `etas-interpreter/.../driver/dispatch/model.rs`, a model call **reserves the *entire* remaining token budget**, capped by the context limit, and **the entire remaining cost budget**. This is hard and safe, but much coarser than Kedge's input + `max_tokens` worst case. Reading the code, it looks like it would serialise concurrent model calls under a single budget; I did not run it to confirm.

### 1.7 Replay and durability

- **Checkpoints are explicit and interpreter-level.** You call `std.runtime.checkpoint(label)`, and an `InterpreterCheckpoint` snapshots the machine frames, handlers, retry state, trace, budget snapshot, storage, resource versions and a **completed-host-boundary ledger** (`etas-interpreter/.../orchestration/checkpoint.rs`). Checkpoints are encrypted (AEAD-sealed) with a host-held replay key (`etas-core/.../replay/seal.rs`). `etas resume <checkpoint>` exists. This is a **VM-snapshot model, not a per-effect write-ahead journal**: work done after the last checkpoint is lost on a crash.
- **Their recovery semantics are close to Kedge G8, but in design docs.**
  - `etas-execution-design.md` §7: *"An uncertain boundary is not replayed as success or blindly re-executed."*
  - The acceptance criteria say resume cannot "reset consumed budgets, duplicate a completed occurrence, or retry an unknown write".
  - Storage writes return `Committed(receipt)`, `NotCommitted` or `Unknown(operation_ref)`, with an idempotency key and a canonical request fingerprint stored in the same transaction, plus authoritative reconciliation (`etas-storage-design.md` §3).
  - This **only covers ETAS's own storage/memory host services**. I found no general per-tool effect class (read-only, idempotent, irreversible) for arbitrary tools.
- **Replay:** `etas replay <trace>` is explicitly **deferred**. The Phase 1 CLI must fail on it (`etas/docs/architect/phase1-cli-design.md`). Randomness replays from checkpoints.
- **Code versioning:** resume refuses on a compilation-identity or code-revision mismatch (`driver/lifecycle/resume.rs`, `revision.rs`). This is strict-only; there is no lenient mode.

### 1.8 Host embedding story

- **There is no Python or TypeScript embedding.** You write agents in the `.es` language and run them with the `etas` CLI. The interpreter can be embedded from Rust; the docs mention an "embedding caller" driving the execution future.
- Integrations (HTTP, GitHub, browser, DB and so on) are re-implemented as Etas packages in EDK. Many are listed as "blocked" on frontend features (`etas-edk/tests/package-status.md`).
- Using ETAS means adopting a new language, standard library and package manager.

### 1.9 Evaluation setup and limits (paper §8)

- **RQ1 (safety):** a coding agent, "Nomo" (120 files, 7,671 lines), of which only the read controller (24 files) was evaluated. It ran **10 deterministic scenarios with scripted model replies** plus 6 compiler fixtures, with "zero mismatches". There was **no adversarial or prompt-injection benchmark** (no AgentDojo and similar), no real-model attack and no comparison with other defenses.
- **RQ2/RQ3:** synthetic workflows, as described in §1.4.
- **RQ4 (self-improvement):** Financial-QA (TAT-QA, 256 questions) went from 69.9% to 78.9% over 5 generations; Patent (50 questions) went from 30% to 72%. There was no baseline without ETAS, so this shows harness evolution works but not that ETAS caused the improvement.
- The paper mentions no budgets, cost, replay or durability at all.

### 1.10 ETAS against Kedge G1–G9

| Kedge | ETAS coverage | Strength | What Kedge promises that ETAS doesn't |
|---|---|---|---|
| **G1 mediation** | Every `perform` goes through the monitor, then the handler or host with row and grant checks. Assumes "complete host mediation". | **Strong inside the language**, and stronger than Kedge because a language closes N1 for code written in it. Proven for the core calculus. | Works only for `.es` programs. No fixed ordering of budget, then approval, then journal entry. |
| **G2 budgets** | `@limits` over Tokens, Cost, WallTime, ContextTokens, Iterations, Attempts and Concurrency; nested accounts; survives checkpoints; **static rejection of unbounded model loops**. | Strong in design, implemented as reservations. | Kedge reserves the true worst case per call (input + `max_tokens`, priced, with fallback chain) instead of the whole remainder; caps per-tool-result size; records the price-table version; has explicitly carved sub-run slices. Neither the paper nor the docs define how ETAS bounds pre-call input. |
| **G3 capabilities** | `@tools` allowlist per agent; host `HostActionGrant::Allow(ActionPattern)` with argument patterns; scope composition only narrows; "unsafe delegation" rejected. Source-level capabilities **removed**. | Medium–strong. | Unforgeable, attenuable capability handles; widening needs approval; task-scoped expiring credentials; **MCP tool-list pinning and hashing** (not found in ETAS). |
| **G4 data flow** | `Trusted`/`Untrusted`/`Secret`/`Sanitized`/`Public` wrapper types. `Untrusted` can't reach `Prompt.system` (compile error). `Secret` can't be prompt-encoded without `declassify`, which is recorded. | Medium: nominal types, explicit and static. | **Automatic label propagation through LLM outputs.** In ETAS, `infer<O>` returns plain `O` (`19-standard-library.md` l.587); the output isn't marked untrusted because the context was. ETAS has no confidentiality lattice and no per-tool-argument flow policy such as "no `secret:*` into `send_email.to`". The trace calculus ignores data. ETAS stops injection into the *system prompt*; Kedge's G4 stops injected data steering *tool arguments*. |
| **G5 approvals** | `Approval.request >> X` ordering enforced; runtime evidence bound to "concrete input hash, actor, decision, freshness" (design doc). | Ordering: strong and proven. Binding to content: designed, not proven. | Kernel-rendered approver description that marks model narration as untrusted; single-use; per-run approval rate limit; journal of what the approver was shown. |
| **G6 journal** | Append-only event trace; encrypted checkpoints; SQLite WAL with `synchronous=FULL` for storage receipts. | Weak–medium. | A per-effect **write-ahead intent before execution**; **hash-chained** tamper evidence; versions of code, policy and price table in every journal; pluggable Temporal/Restate/DBOS backends. |
| **G7 replay** | Not implemented (`etas replay` deferred). | **None.** | All of G7: offline replay with zero calls, loud divergence errors, cut-point replay, call identity for parallel branches. |
| **G8 safe resume** | Checkpoint ledger of completed boundaries; "never retry unknown write"; receipts, idempotency keys and reconciliation for storage. | Medium, and philosophically aligned. | Effect classes on *every* tool (default `irreversible`); idempotency keys derived from call identity passed to tools; in-doubt resolution through reconciliation or a human; the explicit ACRFence rule about never re-asking the model after its decision has acted. ETAS only loses work after the last checkpoint, so the in-doubt window is a whole checkpoint interval. |
| **G9 code changes** | Resume refuses on compilation-identity or code-revision mismatch. | Strong for strict mode. | Lenient mode matched by call identity and payload digest, reporting every effect it couldn't match. |

### 1.11 Is ETAS a research artifact or a usable project?

It is a **very large, very active single-author research prototype**. It is real, installable from source, and has a CLI, LSP and VS Code extension. But it has no releases, it is self-described as "not production-ready", the EDK packages are partly blocked, and there is no Python or TypeScript route. Its architecture docs show careful, Kedge-like thinking about receipts, in-doubt writes and budgets that survive resume. That is a useful independent confirmation of Kedge's design. As a competitor for Python teams it is irrelevant today: it requires a language switch, which is exactly the adoption cost Kedge was positioned to avoid.

---

## Part 2. Chidori

### 2.1 What it is and how mature

- **One Rust binary** (`crates/chidori`) with an **embedded pure-Rust JavaScript engine** (`crates/chidori-js`). The README claims 99.08% on Test262, the official ECMAScript conformance suite. Agents are plain async TypeScript importing the virtual module `chidori:agent`. About 205k lines of Rust. Apache-2.0.
- **Repo stats:** 1,373 stars and 63 forks (many from the earlier 2023–24 Chidori versions; the repo was created 2023-07). Releases go up to **v3.8.1 (2026-08-30)**. Also published to crates.io, PyPI (`chidori`) and npm (`@1kbirds/chidori`).
- **Contributors:** essentially **one** (`kvey`, 335 commits; next is 6).
- **Commit activity:** about 68 commits in June 2026, about 60 in July and 17 in August, then **0 in September, 2 in October and 1 in November**. The last commit was 2026-11-15. Activity has dropped off sharply.
- **Many features:** actors and supervision trees, detached hibernating agents, signals, branching execution, source history, compensations (sagas), an npm package manager without Node, MCP client, OTLP spans with `gen_ai.*` attributes, and golden evals through "tael".

### 2.2 How durability and "byte-for-byte replay" actually work

- **It's a per-host-call journal plus deterministic re-execution, not a VM snapshot** (`docs/replay.md`, `docs/durable-storage.md`, `crates/chidori/src/runtime/host_core.rs`).
  - Every `chidori.prompt/tool/fetch/...` call is a "host call" with a **sequence number**, recorded as a `CallRecord` (`seq, parent_seq, function, args, result, token_usage, ...`) in append-only `records.jsonl`.
  - Resume means **re-running the TypeScript from the top**: a journal hit at that `seq` returns the recorded result, and a miss executes live.
  - Determinism comes from runtime policy: a fixed clock, seeded randomness, and capturing crypto randomness, timers and the virtual filesystem.
- **VM images are an optional optimisation only.** `CHIDORI_MAINLINE_IMAGE` is off by default and only applies to `input()` pauses (`runtime/mainline_image.rs`, `docs/resume-performance.md`). *"The journal stays the source of truth."* Normal resume is O(history) re-execution.
- **Intent records:** each host operation goes into a host-promise table (Pending, then Resolved or Rejected) through a safepoint *before* the effect runs.
- **`CHIDORI_DURABILITY` has three modes:**
  - `besteffort`, the **default**, logs persistence failures and continues;
  - `effect` puts a durability barrier around the intent before and the result after;
  - `strict` stops the run on the first failed write, fsyncs, and gates output on a flush.
- **Mirrors:** S3/R2/GCS, SQLite, Cloudflare Durable Objects. Appends are idempotent by `seq`. A lease gives single-writer ownership.
- **Guarded divergence:**
  - source fingerprints are checked against a manifest before resume (refuse, or opt in with `--allow-source-change`);
  - a completed call replayed with **different arguments** is a hard error (`host_core.rs::replay_completed_host_operation`), unless `CHIDORI_REPLAY_LAX=1`;
  - **by default, a journal miss silently runs live**. Only `chidori verify` / `CHIDORI_REPLAY_STRICT=1` make a miss fatal.
- **Tamper evidence:** no hash chain. The journal is plain JSONL, rewritten atomically at compaction points.

### 2.3 Nondeterministic LLM calls and irreversible effects on resume

- **LLM calls:** recorded outputs are always served on replay. The model is never re-asked inside the journaled prefix. This matches Kedge G7 and the replay half of G8.
- **Irreversible side effects:** in-flight work at a crash is **re-executed: at-least-once by design**.
  - The code returns `HostPromiseState::Pending => Ok(None)`, which falls through to live execution (`host_core.rs` l.217).
  - `main.rs` l.~3007 says: *"In-flight work at a crash re-executes by design (at-least-once)"*.
  - There are **no effect classes, no automatic idempotency keys passed to tools, and no in-doubt state**.
  - **The ACRFence scenario is therefore open.** Suppose an LLM decision is recorded and the tool call it led to (a payment) is in flight at the crash. Resume replays the recorded decision, issues the identical tool call, and pays a second time. Chidori avoids the *diverging-key* version of ACRFence because it replays the LLM output, but not the plain duplicate.
- **Mitigations:** `chidori.compensation.register` provides manual saga rollback (`runtime/compensation.rs`), and `--retry-failed` gives explicit repair. Both are operator-driven.

### 2.4 Sandbox and permission model (`docs/sandbox-model.md`)

- **Engine level:** a capability-confinement sandbox. The engine has no ambient authority. It has an opcode budget, a polled memory ceiling and an optional deadline.
- **OS level:** with `--isolate`, a process-per-run broker using Linux namespaces, Landlock, a seccomp *denylist*, or macOS Seatbelt. This is on by default **only for the CLI on Unix**. Embedders and non-Unix get the in-process sandbox only. The Seatbelt path is "runtime-unverified".
- **Policy:**
  - Rules are first-match on target (`http`, `workspace:*`, `tool:<name>`, `app_data:*`) with `match_args` JSON-subset or substring matching.
  - Decisions are `always_allow`, `ask_before` or `never_allow`.
  - Profiles: `untrusted` (deny-by-default, the default for `serve`), `supervised` (ask-before, the default for `run`), and `--trusted` (allow everything).
  - **LLM prompts, `callAgent`, memory and so on are never gated.**
- **Approvals:**
  - The prompt shows the runtime's `(target, args)`.
  - Approvals are **cached per (target, args) for the rest of the run**, and the human can click **"[a]ll further <target> calls this run"**. That is a human-granted widening, which is the pattern behind the 58% approval-to-abuse result.
  - There is no expiry and no single-use.
  - The per-session profile is "stricter-wins".
- **MCP:** a hand-rolled JSON-RPC client. Tools are discovered at startup, with **no pinning or hashing of the tool list**.
- **No data-flow or taint labels at all.**

### 2.5 SDKs and budgets

- **Python and TypeScript SDKs are HTTP clients only** for `chidori serve`. The Python one uses only the standard library. *"Can I write agents in Python? No — agents are TypeScript"* (`docs/faq.md`). Raw VM snapshot bytes stay on the server.
- **Budgets:** **there are no hard token or cost budgets.** Cost is "deliberately approximate … not a billing-grade number … advisory, never a reason to fail a run" (`runtime/cost.rs`). The only limits are per-call `maxTokens`, `ctx.compact({budgetTokens})` for context-window management, and the opcode, memory and deadline limits.

### 2.6 Chidori against Kedge G1–G9

| Kedge | Chidori coverage | Strength | What Kedge promises that Chidori doesn't |
|---|---|---|---|
| **G1 mediation** | All effects are host calls, and the sandbox gives JS no ambient authority. | **Strong for its own engine**, stronger than Kedge's N1 because it is a sandbox rather than a library. | A fixed check pipeline (capability, then policy, then budget, then approval, then journal). LLM calls and sub-agents aren't policy-checked. |
| **G2 budgets** | None as hard limits; cost is advisory. | **None.** | Everything in G2. |
| **G3 capabilities** | Per-target allow/ask/deny rules with argument matching; session profiles can only tighten. | Weak–medium (ACL style, not capabilities). | Unforgeable, attenuable handles; sub-run subsets (`callAgent` shares the parent's context); widening only through approval; MCP pinning. |
| **G4 data flow** | None. | **None.** | Everything in G4. |
| **G5 approvals** | Runtime-rendered `(target,args)`; durable pause to disk; approve over HTTP. | Medium. | Single-use and expiry (Chidori caches per args and offers "all further"); rate limits; labels shown to the approver; model narration marked untrusted. |
| **G6 journal** | Per-host-call journal; intent before effect under `effect`/`strict`; mirrors; leases. | **Strong operationally**, but the default is besteffort. | Write-ahead as the default and not optional; hash chain; policy and price-table versions in the journal. |
| **G7 replay** | Byte-identical replay, zero LLM calls, argument-level divergence errors, `verify` for CI, `--until-seq` cut points, OTLP. | **Strong; the best I've seen.** | A miss falls through to live by default (Kedge: always loud). Kedge call identity uses the task path, not a sequence number. |
| **G8 safe resume** | Completed calls are never repeated; in-flight calls re-execute (at-least-once); manual compensation. | Weak for irreversible effects. | Effect classes with default `irreversible`; idempotency keys from call identity; in-doubt state with reconciliation or human resolution; zero duplicate payments. |
| **G9 code changes** | Source-fingerprint refusal; `--allow-source-change` with argument-level divergence on the prefix; source history. | **Strong**, close to Kedge's strict and lenient modes. | Kedge lenient mode matches on call identity *and* payload digest and reports unmatched effects. Chidori is near-equivalent. |

---

## Part 3. Implications for Kedge

### 3.1 What to borrow

**From ETAS:**

1. **Persistent request summaries and "handlers don't erase evidence".** For Kedge, a mock or dry-run tool interceptor should still journal and policy-check the *request*. This matters for G7 cut-point replay with mocked effects: mocked effects must pass the same G3–G5 checks and appear in the journal as "requested, handled by mock".
2. **Ordering contracts as an add-on to G5.** `G >> A` ("an approval request before every `delete_*`") and `+op`/`-op` allow and deny sets, compiled to a DFA and checked at runtime per run. This is cheap to add to the kernel as a runtime monitor, and the DFA construction (left quotients, prefix-closed languages) is simple and has been validated by them.
3. **A later `kedge check` static pass over Python** (the idea in the brief). It is feasible only in a weak form: find `run.tool(...)`/`run.llm(...)` call sites, build an over-approximate request summary per function, and check it against the same trace specs. Report "proved / violated / residual" exactly as ETAS does, but **always keep the runtime monitor**, because Python can't give soundness. Their three modes (strict, normal, audit) are a good UX model. Set expectations: a lint, not a proof.
4. **Reject unbounded agent loops with no budget.** As a runtime and lint rule: a run with no token or cost or step budget is refused in strict mode.
5. **Storage outcome vocabulary.** `Committed(receipt)` / `NotCommitted(reason)` / `Unknown(operation_ref)`, with the idempotency key and **canonical request fingerprint stored atomically with the write**, and "the same key with a different request must fail". This matches G8; adopt the names and the "same key, different fingerprint is an error" rule.
6. **Seal checkpoints with a host-held key.** Journals contain prompts and secrets; encrypting at rest with a key provider (credentials never stored in the artifact) is worth copying.
7. **Context-selection ideas (P2 and P3)** as *optional, labelled-as-lossy* features: prune the tool catalog to granted capabilities (free in Kedge, since grants are known), and let developers project tool results. Never claim 67.8%.

**From Chidori:**

1. **The durability tiers (`besteffort`, `effect`, `strict`) are a good product UX**, but Kedge should keep write-ahead as the *only* behaviour for effectful calls. A barrier only at effects (not on pure records) is the right cost model.
2. **`verify` as CI:** export a minimal fixture (journal, manifest, input, output), replay in the strictest posture (no providers, miss is fatal, byte-identical output, journal fully consumed). This is a concrete design for G7's "incidents into tests"; copy the exit-code discipline and "fully consumed" rule.
3. **`--until-seq` and `--retry-failed`** as first-class journal operations. These map directly to G7 cut-point replay.
4. **Argument-level divergence**, while ignoring derived digest fields, and **naming the cause** (for example, "the model changed" rather than "the code changed"). Record the resolved model in the run manifest so resume uses it by default.
5. **Leases** (`lease.json` with CAS) for single-writer resume; **idempotent appends keyed by sequence**; conditional-write mirror protocol. Useful before the Temporal backend.
6. **Compensation registration** (sagas) as an optional pattern on top of N4. Run it explicitly and only once.
7. **OTLP spans per effect** with `gen_ai.*` attributes and the run id, so traces point back to replayable runs.
8. **Don't copy:** sequence-number call identity for parallel work, approval caching and "all further" widening, besteffort as the default, or silently falling through to live on a miss.

### 3.2 Does either undermine Kedge's positioning?

- **Chidori is the closest thing to "embeddable durable sandboxed agent runtime"**, and its replay and resume are more polished than anything Kedge has. **It doesn't occupy Kedge's position** for four reasons:
  1. **It isn't usable from Python**: agents must be TypeScript running in its own JS engine; the Python SDK is an HTTP client.
  2. **It has no hard budgets, no data-flow labels and no effect-bound single-use approvals**, which are three of Kedge's headline security guarantees.
  3. **It is at-least-once for in-flight irreversible effects**, which is exactly what Kedge's G8 is about.
  4. It's a single maintainer and activity collapsed after August 2026.
- **The risk:** Chidori owns the *message* "durable, replayable, resumable, zero-token replay" and has 1.4k stars. Kedge should not lead with replay; it should lead with **enforcement**: budgets, capabilities, labels and bound approvals. Replay and safe resume are the supporting guarantee, with "no duplicate payment on resume" as the sharp line against Chidori. The G8 demo (crash, resume, zero duplicate payments) shows exactly what Chidori's own code says it doesn't do.
- **ETAS doesn't undermine Kedge commercially** (it's a new language, one author, no releases), but it **raises the academic bar**. A reviewer will ask why a library instead of a language, and ETAS is the answer to cite: the language buys proofs and closes N1, but at the cost of a rewrite. Kedge's N1 honesty and its "language front end later" plan (§6) line up with this. Cite ETAS as related work for G1 and G5 ordering, and note that it has no replay, no automatic label propagation and no per-tool effect classes.
- **Validation signal:** both independent projects converge on Kedge's core: mediate every effect, journal or checkpoint, never blindly retry unknown writes (ETAS's design), refuse resume on code change (both), approvals as recorded effects (both). The design is not idiosyncratic.

### 3.3 Spec actions worth considering

- **G5:** add explicit wording that a cached or blanket approval ("allow all further") counts as a capability *widening* and goes through G3's rule. This is the gap Chidori shows.
- **G7:** state that a journal miss during replay is always fatal, with no lax mode by default. Chidori's default fall-through is the counter-example.
- **G1/G7:** say how mocked or handled effects are journaled and checked (ETAS persistent requests).
- **G2:** consider a static or lint rule, "no unbudgeted agent loop", following ETAS.
- **New optional feature:** ordering specs (`approval >> delete_*`) as a runtime DFA monitor over the journal.

---

## Sources

- ETAS paper: https://arxiv.org/abs/2607.17780 (v2 HTML read in full)
- ETAS code: https://github.com/etas-project (etas, etas-core, etas-interpreter, etas-frontend, etas-edk)
- Chidori: https://github.com/ThousandBirdsInc/chidori (docs/replay.md, docs/durable-storage.md, docs/sandbox-model.md, docs/faq.md, crates/chidori/src/runtime/{host_core,snapshot,cost,compensation,mainline_image,capability}.rs, crates/chidori/src/main.rs)
