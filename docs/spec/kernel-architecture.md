# Jackline kernel architecture (draft)

**Status:** Implemented living design document (originally Draft 0.1, 2026-12-02). See [Architecture](../concepts/architecture.md) for the current module map and refactoring notes.
**Date:** 2026-12-02
**Builds on:** [`guarantees.md`](guarantees.md) (what the kernel promises) and [`python-api.md`](python-api.md) (what developers see)

This document describes how the Rust kernel is built: its parts, the data it keeps, and how the Python layer talks to it. The design choices come from the technical feasibility research (`research_notes/Kedge language due diligence/technical_feasibility.md`) and the competitor deep read (`docs/competitors.md`).

## 1. Constraints that shape everything

| Constraint | Where it comes from | Consequence |
|---|---|---|
| The host executes effects | Effects are calls into the developer's own SDKs, tools and MCP sessions, which live in Python. Running tokio inside the kernel and bridging it to asyncio is the riskiest part of the bindings (feasibility notes, section 6). | The kernel never does network I/O and never owns an async runtime. It decides; the host acts. |
| The journal is the source of truth | Every production durable-execution system (Temporal, Restate, Inngest, DBOS) uses journal-and-replay, not snapshots. | Resume and replay re-run the agent function and feed it recorded results. No VM or stack snapshots. |
| One core, several hosts | Python first, Node second, WASM later (spec section 6). | The core is a pure state machine with no I/O, so each binding is thin. |
| Deterministic | Replay must give the same decisions every time (G7). | No clocks, randomness or hash-map iteration order inside decisions. Time comes from the host and is journaled. |
| Small and auditable | It's a security component (G1–G5). | Few dependencies, no `unsafe` outside the FFI layer, fuzzed parsers. |

The resulting pattern is called **sans-IO**: the kernel is a state machine that is told what happened and answers what may happen next. Well-known Rust examples are `quinn-proto` (QUIC) and `rustls` at its core.

## 2. The big picture

```mermaid
flowchart LR
    subgraph Host["Python process"]
        A["Agent function<br/>(developer code)"] --> P["jackline package<br/>(pure Python)"]
        P --> M["Model adapters<br/>tool wrappers<br/>MCP client"]
        M --> W["Outside world<br/>LLM APIs, tools, MCP servers"]
        P <--> N["_jackline<br/>(PyO3 binding)"]
    end
    subgraph Kernel["Rust kernel (sans-IO)"]
        N <--> C["Run state machine"]
        C --> B["Budget ledger"]
        C --> L["Label & handle store"]
        C --> PE["Policy engine"]
        C --> J["Journal writer"]
    end
    J --> S[("Journal store<br/>SQLite now, Temporal later")]
```

- **`jackline` (pure Python):** the public API from `python-api.md`. It handles async, decorators, model adapters, tool wrappers and the MCP client. It contains no security decisions.
- **`_jackline` (PyO3):** converts between Python and Rust values and holds the kernel handle. It also calls out for the few things only the host can do, such as opaque policy rules (section 7).
- **The kernel:** all checks, all state, all journal writes. Every security decision is made here.

## 3. The effect protocol

Everything the kernel does hangs off one two-step protocol. The host **proposes** an effect, the kernel answers, the host **executes** it if allowed, then **completes** it.

```mermaid
sequenceDiagram
    participant H as Host (Python)
    participant K as Kernel
    participant S as Journal store
    H->>K: propose(run, task_path, effect)
    K->>K: assign call identity, digest
    alt resume or replay, effect already recorded
        K-->>H: Replayed(result handles)
    else
        K->>K: capability → policy → budget reservation
        alt refused
            K->>S: append Refused
            K-->>H: Refused(explanation)
        else needs approval
            K->>S: append ApprovalRequested
            K-->>H: NeedsApproval(request)
            H->>K: decide(approval_id, decision)
        end
        K->>S: append Intent (durable before returning)
        K-->>H: Allowed(effect_id, idempotency_key, deadline)
        H->>H: execute (LLM call, tool, MCP)
        H->>K: complete(effect_id, outcome)
        K->>K: settle budget, attach labels, store value
        K->>S: append Result
        K-->>H: Completed(handles)
    end
```

### The calls

| Call | Purpose | Returns |
|---|---|---|
| `start_run(config)` | Create a run: budget, grants, policy, versions | `RunId` |
| `propose(run, task_path, effect)` | Ask permission for one effect | `Replayed`, `Refused`, `NeedsApproval`, `Allowed` or `InDoubt` |
| `decide(approval_id, decision)` | Record a human decision | the updated proposal outcome |
| `complete(effect_id, outcome)` | Report what happened: success with a value, failure, or cancelled | handles for the result |
| `reveal(handle)` | Read a value, raising the context label | the value |
| `endorse / declassify(handle, evidence)` | Explicitly change a label. Evidence is either the ID of a completed check effect whose trusted result was `true`, or a journaled reason from host code | a new handle |
| `spawn(run, task_path, budget, grants)` | Start a sub-run | `RunId` |
| `resolve(effect_id, receipt)` | Settle an in-doubt effect | — |
| `end_run(run, outcome)` | Close the run and release unused budget | final usage |

**An effect description** is plain data, so the kernel can check and hash it without knowing anything about Python:

```rust
struct Effect {
    kind: EffectKind,            // Llm | Tool | Approval | Clock | Random | SubRun
    target: String,              // "anthropic:claude-opus-5-5", "issue_refund", "mcp:github/list_issues"
    capability: Option<CapId>,   // which granted capability is being used
    args: Vec<Arg>,              // each arg is a handle reference or a literal value
    cost_bound: CostVector,      // worst case, computed by the model adapter or the tool declaration
    effect_class: EffectClass,   // ReadOnly | Idempotent | Irreversible
    host_approval: bool,         // the host asked for approval="required"
    mocked: bool,                // answered by a test mock; checked and journaled like any other (G7)
}
```

**Why the host computes the cost bound:** only the model adapter knows the provider's token counting and `max_tokens`. The kernel doesn't trust it blindly, though. It checks the bound against the price table for the declared model, and refuses models it has no price for when a money budget is set (G2).

**Why the intent is durable before `Allowed`:** that's the write-ahead rule (G6). If the process dies after `Allowed`, the journal shows an intent with no result, which is exactly how in-doubt effects are detected on resume (G8).

## 4. Call identity and determinism

Replay and resume match effects by **call identity**, not by order of completion (G7).

```text
call identity = task path + sequence number within that task
                e.g.  root/2/0 #3   (root task, 3rd gather, 1st branch, 4th effect)
```

- **Task paths come from the Python layer.** It keeps the current path in a `contextvars` variable, which asyncio tasks inherit. `run.gather(a, b, c)` gives its branches the paths `…/n/0`, `…/n/1` and `…/n/2` by position, so the paths stay the same however the branches finish.
- **The payload digest** is a BLAKE3 hash of the effect's canonical encoding: its kind, target, capability and arguments. Handle arguments are encoded by the digest of their value plus their label, so changing either changes the digest. The digest is computed *before* secrets are redacted for storage, so redaction never causes false divergence (borrowed from Nudge).
- **Canonical encoding** uses deterministic CBOR (RFC 8949, section 4.2) so the same data always hashes the same, in Rust, Python and later Node. Golden test fixtures check this across languages (borrowed from Nudge). One deliberate difference from RFC 8949's preferred form: non-integer numbers are always encoded as 64-bit floats, never shortened, which keeps encoders in other languages trivial.
- **Floats must round-trip exactly** through the stored JSON, or the hash chain breaks. M1 found this the hard way: `serde_json`'s default float parser is fast but not exact, so the kernel enables its `float_roundtrip` feature, with a regression test.

**On resume or replay, `propose` looks the identity up in the journal:**

| Journal has… | Digest matches? | Kernel answers |
|---|---|---|
| Intent and result | yes | `Replayed` with the recorded result |
| Intent and result | no | `Divergence` error (G7), or in lenient mode (G9) a reported mismatch and a live call |
| Intent, no result | — | `read_only`: run again · `idempotent`: run again with the same key · `irreversible`: `InDoubt`, run the tool's `reconcile` or stop (G8) |
| Nothing | — | strict replay: `Divergence` · resume: continue live |

## 5. Labels and the handle store

### Labels

```rust
struct Label {
    integrity: Integrity,        // Trusted | Untrusted  (lattice, more levels later)
    readers: Readers,            // Public | Set<Principal>
    tags: BTreeSet<Tag>,         // e.g. "secret:payments"
    sources: SmallVec<EffectId>, // provenance, for explanations and approvals
}
```

**As built in M3:** labels live in their own crate, `jackline-policy`, with the rule engine and capability constraints. Per-field labels cover top-level fields only; deeper paths inherit their top-level field's label. `endorse` and `declassify` act on the exact path a handle points to, so endorsing `triage.order_id` never endorses `triage.category`. An early draft got this wrong, and it was caught in review before any test ran.

**Joining two labels** takes the lower integrity, the intersection of readers, and the union of tags and sources. Structured values carry a **label tree** that mirrors their shape, so each field of a `Triage` or `Ticket` has its own label.

**Labelling a result on `complete`:**

- **LLM results:** the join of everything in the call's context (spec G4).
- **Tool results:** the tool's declared label tree, with integrity lowered to the join of the call label and the argument labels. A result is never more trusted than the call that produced it, unless the tool was declared `independent_of_args` (spec G4).

### Where values live

**Values live in the kernel, not in Python.** A Python `Handle` object holds only an ID. This is a deliberate choice:

- **The journal needs the values anyway.** Replay returns them, and audits show them.
- **It makes accidental leaks harder.** Python code can't read a handle's content through attributes or `repr` without going through `reveal()`. It's not airtight: N1 already says a determined host can get around it. But it stops the common mistakes.
- **Cost is negligible.** Converting a value takes microseconds; the LLM call around it takes seconds.

Values are stored as a JSON-like tree (`Value::{Null, Bool, Int, Float, Str, Bytes, List, Map}`). Tool results must therefore be serialisable. Pydantic models, dataclasses and plain types are converted automatically. Large binary results (files, images) go into a content-addressed blob store next to the journal, and only their hash goes into the journal entry (open question K5).

**LLM results store both the raw provider response and the parsed value.** A parser fix then never breaks replay (feasibility notes, section 7).

### The context label

Each run has a context label in the kernel. `reveal()` joins the revealed value's label into it, and it never goes down. Every `propose` attaches it as the call label, or the model's output label for model-proposed calls (G4). Sub-runs start at their parent's context label.

## 6. The budget ledger

```rust
struct CostVector { usd_micros: u64, input_tokens: u64, output_tokens: u64,
                    steps: u32, context_tokens: u64, approvals: u32 }   // wall-clock tracked separately

struct Account { limit: CostVector, reserved: CostVector, spent: CostVector,
                 deadline: Option<Instant>, parent: Option<AccountId> }
```

- **One account per run.** A sub-run's account is carved out of its parent's when spawned: the child's whole limit counts as reserved in the parent. When the child ends, its unused amount is released back.
- **Reservation is all-or-nothing across every dimension.** `propose` reserves the effect's `cost_bound`. If any dimension doesn't fit, nothing is reserved and the effect is refused (G2).
- **Settlement on `complete`** replaces the reservation with the actual cost. If the actual cost is higher than the bound, for example because a provider ignored `max_tokens`, the overshoot is recorded as a `BudgetViolation` event and reported. That case shouldn't happen, and the journal makes it visible if it does.
- **Wall-clock deadlines.** The kernel computes each effect's deadline from the run's deadline and returns it with `Allowed`. The Python layer enforces it with `asyncio.timeout` and reports `complete(cancelled)`. The kernel can't cancel host I/O itself; the design keeps that honest by journaling the actual overshoot.
- **Oversized tool results.** On `complete`, a result larger than the run's `max_tool_result_tokens` is stored but marked oversized. Proposing an LLM call that would put it into the model's context is refused with an explanation, so the host can trim it first. This is the defense against outputs that inflate input costs (spec G2).
- **How the worst case is computed (as built in M2):**
  - *Input tokens:* by default a safe overestimate of one token per byte of the prompt's JSON, plus framing overhead. Real tokens are several bytes, so this over-reserves; the Anthropic adapter's `count_tokens=True` uses the provider's counting endpoint instead (with a 35% margin when fallbacks are on, since another model may tokenize differently). The bound is computed only in live runs, so replay never makes the extra request.
  - *Money:* input priced at the cache-write rate (the most expensive way input can be billed), output at the output rate, long-context rates where they could apply. With server-side fallbacks on, rates are raised to at least a $5 / $25 per MTok ceiling, because the API chooses the fallback model.
  - *Rounding:* costs are summed exactly and rounded up once, so a split actual cost can never exceed an unsplit bound. An early version rounded each part separately and the tests caught it.
- **Time is journaled.** The current time is passed in with each call and recorded, so replays see the same clock.
- **Invariant** checked by property tests after every operation: for every account, `spent + reserved ≤ limit`, and the sum of child limits ≤ the parent's limit.

## 7. The policy engine

**Policies are compiled into a small intermediate form (IR)** that the kernel evaluates:

```rust
enum Rule {
    RequiresTrusted { tools: Glob, args: Option<Vec<ArgPath>>, otherwise: Otherwise }, // Refuse | Approve
    NoFlow { tags: Glob, into: Vec<ArgSelector>, unless: Option<Exception> },
    ApproveIfUntrusted { tools: Glob },
    Opaque { id: RuleId, version_hash: Digest },  // Python escape hatch
}
```

- **Evaluation order is fixed:** capability check, then every rule in order. The decision is the strictest outcome (refuse beats approve beats allow). It always comes with two messages:
  - **for the developer:** each rule that fired, the labels involved and their sources, which is what `PolicyViolation.explain()` prints;
  - **for the model,** in agent loops: a short fixed message generated by the kernel that never includes untrusted argument content (spec G4).
- **Opaque Python rules** are evaluated by calling back into Python during `propose`. The callback receives only the effect description and labels, and must be pure. Its answer is journaled, so replay can check whether it changed.
- **Widening detection (G3).** Changing grants or the policy mid-run requires an approval if the change could allow anything new. For declarative rules, the kernel compares old and new structurally: removing a rule, loosening a glob or adding an `unless` is a widening. Any change to an opaque rule counts as a widening. A full solver-based comparison, as in Progent, is a later improvement.
- **Export.** The IR serialises to YAML for review by security teams (D4) and loads back identically. A round-trip test guarantees that.

## 8. Approvals

- **An approval request** contains the effect digest, a kernel-generated summary of the tool and arguments, the labels that triggered it with their provenance, and the model's note marked as untrusted (G5).
- **The decision is bound to the digest,** which covers arguments and their labels. A decision for a different digest is rejected.
- **As built in M4:** resume is a third kernel mode beside live and replay. It reuses recorded results, appends new entries to the same journal (continuing the hash chain), and skips re-writing bookkeeping entries (grants, reveals) while it re-runs recorded work. A decision supplied for a paused run applies only if the call's digest, which covers its arguments and their labels, matches the request the human saw. An early draft applied it regardless; review caught it before any test ran.
- **Pausing.** When the host's approver chooses to pause, the run's state is already fully in the journal. `end_run(paused)` releases nothing: reservations stay held, as the spec requires. Resuming later re-runs the agent function from the journal and delivers the decision at the matching call identity.

## 9. The journal

### Entries

| Entry | Written when |
|---|---|
| `RunStarted` | `start_run`: config, budget, grants, policy hash, price-table version, Jackline version, code version |
| `Intent` | Before an allowed effect executes (durable) |
| `Result` | On `complete`: outcome, value or blob hash, labels, actual cost |
| `Refused` | A check refused an effect, with the explanation |
| `ApprovalRequested` / `ApprovalDecided` | Around every approval |
| `Reveal`, `Endorse`, `Declassify` | Every label-relevant host action |
| `GrantChanged`, `PolicyChanged` | Widening or narrowing mid-run |
| `SubRunStarted` / `SubRunEnded` | Around sub-runs |
| `InDoubtResolved` | `resolve` or a `reconcile` result |
| `BudgetViolation` | Actual cost exceeded its bound |
| `RunEnded` | Final status and usage |

- **Every entry carries** its sequence number, the hash of the previous entry and its own hash (BLAKE3), making the journal tamper-evident (G6).
- **The format is versioned and will be published as an open spec,** with a validator and conformance tests (borrowed from Nudge). Exporters can write other formats, such as OpenTelemetry spans linked to the run (borrowed from Chidori).

### Stores

```rust
trait JournalStore {
    fn append(&self, run: RunId, entries: &[Entry], durability: Durability) -> Result<()>;
    fn read(&self, run: RunId) -> Result<Vec<Entry>>;
    fn list(&self, filter: RunFilter) -> Result<Vec<RunSummary>>;
}
```

- **SQLite first:** WAL mode with `synchronous=FULL` for intents, one row per entry, one database file per project by default.
- **Temporal later (D3):** how a Jackline run maps onto Temporal is still open (K4). The likely shape is one Temporal workflow per run, with each allowed effect as an activity, so Temporal's own history plays the role of the journal store.
- **Encryption at rest** is a later option (borrowed from ETAS).

## 10. Concurrency and threads

- **Each run's state sits behind its own lock.** Kernel operations take microseconds, so a lock per run is simpler than anything clever and is fine for `run.gather`.
- **The kernel is `Send + Sync`.** It works with regular CPython (the binding releases the GIL during journal writes) and with free-threaded Python 3.14+.
- **Journal writes are the slow part.** An fsync takes about a millisecond on an SSD. Intents for concurrent effects in a `gather` are written in one batched transaction (group commit), so N parallel calls cost one fsync, not N.

## 11. Bindings and packaging

| Package | Contents | Built with |
|---|---|---|
| `jackline` (PyPI) | Pure-Python API, adapters, CLI entry point | — |
| `_jackline` (inside the wheel) | PyO3 module over the kernel | maturin |
| Wheels | abi3 wheels for CPython 3.10+, plus separate free-threaded wheels per CPython version (no abi3 equivalent exists for free-threaded builds) | maturin + GitHub Actions |
| `jackline` (crates.io) | The kernel as a Rust library, and the `jackline` CLI | cargo |
| `jackline` (npm), later | napi-rs binding over the same kernel | napi-rs |

**Rust workspace layout** (as built in M1; the entry format and `JournalStore` trait live in `jackline-core` so the state machine can use them without a circular dependency):

```text
crates/
  jackline-core      types, labels, values, identity, canonical encoding, journal entries,
                     hash chain, JournalStore trait, the run state machine
  jackline-budget    the ledger                                        (M2)
  jackline-policy    rule IR, evaluator, widening comparison, YAML export (M3)
  jackline-journal   the SQLite store
  jackline-pricing   versioned price tables and token-bound helpers (data, updated often)
  jackline-py        PyO3 binding
  (CLI)              built in Python instead (python/jackline/cli.py): replay and verify must
                     import and re-run the user's agent code.
python/jackline/     the pure-Python package
```

## 12. Performance targets

These are targets to measure against, not promises (N8).

| Measure | Target |
|---|---|
| Kernel time per effect, excluding the journal write | under 100 µs |
| Journal write per effect (SQLite, fsync) | about 1 ms, amortised across a `gather` |
| Memory per idle run | under 50 KB plus stored values |
| Import time of `jackline` | under 50 ms |
| Replay speed | over 10,000 effects per second |

For comparison, a single LLM call takes 1–30 seconds, so Jackline's overhead should stay well under 1% of an agent's run time.

## 13. How the guarantees are tested

| Guarantee | Main technique |
|---|---|
| G1 | Property tests (proptest) generating random API call sequences, checking every effect's journal trail |
| G2 | Property tests on the ledger invariant after every operation; crash-and-resume budget tests |
| G3 | Property tests that `narrow()` never widens; structural widening tests on policy diffs |
| G4 | Unit tests per rule; AgentDojo runs; the host-branch scenario from the API doc |
| G5 | Mutation tests: change any argument or label after approval and expect rejection |
| G6 | Crash injection between every pair of steps; tamper tests on the hash chain; fuzzing the entry decoder (cargo-fuzz) |
| G7 | Record live runs, replay with networking disabled; mutation tests for divergence |
| G8 | The crash-resume-budget demo with zero duplicate payments; in-doubt tests per effect class |
| G9 | Version-skew tests |

Golden fixtures for canonical encoding and digests are shared between Rust and Python tests.

## 14. Build order for the prototype

Each milestone ends with something demonstrable.

| Milestone | Scope | Done when |
|---|---|---|
| **M1. Journal and replay** ✅ | `jackline-core`, `jackline-journal`, identity, digests, SQLite store, `propose/complete`, Python `jl.start` with one model adapter | A recorded agent replays offline with zero calls; changing one call raises `Divergence`. **Done 2026-12-02** (`examples/m1_replay_demo.py`) |
| **M2. Budgets** ✅ | `jackline-budget`, pricing, sub-runs, deadlines | Fuzzed ledger invariant holds; a runaway loop stops before its budget. **Done 2026-12-02** (`examples/m2_budget_demo.py`) |
| **M3. Capabilities and labels** ✅ | grants, `narrow`, MCP pinning, handles, `reveal`, context label, policy IR | The injected-refund example from the API doc is refused. **Done 2026-12-02** (`examples/m3_injection_demo.py`). AgentDojo moved to M5: it needs real model calls and a sizable integration |
| **M4. Approvals and resume** ✅ | approvals, pausing, effect classes, in-doubt handling, `reconcile`, code versions | Crash/resume/budget-stop demo with zero duplicate payments. **Done 2026-12-02** (`examples/m4_crash_resume_demo.py`, with a real process kill) |
| **M5. Alpha** (in progress) | CLI, docs written for LLMs (`llms.txt`), AgentDojo numbers against FIDES, wheels for all platforms | The alpha release bar in the spec is met. **Done:** `run.agent()`, the CLI, `llms.txt`, CI with wheel builds. **Open:** AgentDojo numbers ([plan](../benchmarks/agentdojo-plan.md), needs an OK to spend), a real-API test, a PyPI release |

## 15. Open questions

- **K1. Canonical encoding.** Deterministic CBOR is compact and well specified, but less familiar than JSON. Canonical JSON (RFC 8785) is easier to debug. The journal could store JSON for readability while digests use CBOR.
- **K2. Durability for read-only intents.** G6 requires every intent to be durable before execution. For `read_only` effects, re-running is harmless, so their intents could be buffered and written with their results. That would cut journal writes roughly in half for search-heavy agents, but it needs a spec change.
- **K3. Opaque rule callbacks.** Calling Python from inside `propose` is simple, but makes the kernel depend on host code being pure. An alternative is evaluating opaque rules on the Python side before proposing, and journaling the answer.
- **K4. Temporal mapping.** One workflow per run with effects as activities is likely, but approvals, pauses and sub-runs need a concrete design.
- **K5. Blob store.** Where large results live (next to the SQLite file, in object storage), and how long they're kept.
- **K6. Streaming responses.** Streaming LLM output is common. The kernel can treat a stream as one effect, completing when it ends, but tokens shown to a user before completion have already left the system. How to label streamed text needs a decision.
