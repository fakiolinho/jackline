# Kedge: Technical Feasibility and Prior Art (as of Dec 2026)

Notation: claims marked **[unverified: background knowledge]** come from the researcher's prior knowledge, not from a source fetched in this session. The report writer should treat them as plausible but unconfirmed. Research budget was limited (about 15 tool calls), so several areas rest on background knowledge and are flagged.

## 1. Embeddable scripting VMs in Rust: build own VM or build on one?

### Takeaway
Rust has a crowded, mature field of embeddable engines: Rhai, Rune, Koto, Roto, mlua (Lua 5.x, LuaJIT, Luau), Boa and rquickjs (JS), and Starlark-rust. None of them offers serializable continuations, which is the feature Kedge's durable-run design depends on most. Starlark-rust has the closest semantics (deterministic and hermetic by design) but cannot suspend mid-execution. The realistic path is a purpose-built bytecode VM whose frames and heap are serializable from day one. It should borrow ideas freely (Starlark's freeze and determinism, Lua's compact register VM, Rhai's Rust-embedding ergonomics) rather than fork an engine.

### Cited Findings
- **script-bench-rs** is the main cross-engine benchmark. It measures evaluation speed and Rust interop cost. Its current environment lists boa v0.22.0, koto v0.16.1, mlua v0.12.2 (Lua 5.5 and Luau), rhai v1.26.1, roto v0.12.0, rquickjs v0.14.0, wasmi v2.0.0 and wasmtime v49.0.2. The timings exist only as a chart image ("Sort Rust objects"), so no numbers could be extracted. An older revision listed mlua v0.10.2, Rhai v1.20.0 and Rune v0.13.4. — [script-bench-rs](https://github.com/khvzak/script-bench-rs); [ecosyste.ms mirror](https://awesome.ecosyste.ms/projects/github.com%2Fkhvzak%2Fscript-bench-rs)
- The engines differ in design. Rhai is dynamically typed and reference-counted, Rune has a full VM, and Roto compiles to bytecode. One practitioner frames the tradeoff as "faster iteration with Rhai vs faster execution with Roto, with Rune in the middle but heavier". This is a single Hacker News comment, so it is weak evidence. — [HN thread](https://hn.nuxt.dev/item/42738753)
- A Nov 2026 survey recommends Rune for long-lived, hot-reloaded code that benefits from async, and mlua when users already know Lua. mlua exposes Lua 5.1 through 5.5, LuaJIT and Luau behind one API. Rhai had about 5.8k GitHub stars and Rune about 2.35k. — [pistack.xyz survey](https://www.pistack.xyz/posts/2026-11-05-rust-embedded-scripting-rhai-rune-mlua/)
- Rhai's own docs position it as a thin dynamic layer over Rust code, not a language for whole applications. Rhai is a tree-walking AST interpreter. — [Rhai benchmarks page](https://rhai.rs/book/about/benchmarks.html); tree-walking design **[unverified: background knowledge]**
- Starlark-rust describes itself as a deterministic language implementation inspired by Python 3 and built for build-system configuration. Meta took over maintenance from Google, and it is Apache-2.0 licensed. Meta chose Starlark for its "simplicity and determinism", so that every user sees the same configuration every time, which enables caching. — [Meta developer blog 2021](https://developers.facebook.com/blog/post/2021/04/08/rust-starlark-library/); [Buck2 engineering post](https://engineering.fb.com/2023/04/06/open-source/buck2/)
- Buck2's core is Rust, and its rules are Starlark interpreted by that library. Hermeticity in Buck2 comes from remote execution, not from the language: local build steps are not sandboxed. — [Buck2 README](https://raw.githubusercontent.com/facebook/buck2/main/README.md); [Buck2 engineering post](https://engineering.fb.com/2023/04/06/open-source/buck2/)
- Starlark has no `while` loops or recursion by default, freezes values after module load, and has a static typechecker. Starlark-rust uses a copying GC heap with frozen heaps shared across threads. **[unverified: background knowledge]**
- A 2020 survey of Rust embeddable languages gives older context (Dyon, Gluon, Ketos and others). Gluon and Dyon development has largely stalled since then. — [boringcactus survey 2020](https://boringcactus.com/2020/09/16/survey-of-rust-embeddable-scripting-languages.html); stall **[unverified: background knowledge]**

### Inferences
- **Do not build on Rhai.** A tree-walking AST interpreter holds its state on the Rust native stack, so mid-execution suspension and serialization would mean a rewrite.
- **Lua via mlua** is the fastest option, and Eris-style persistence exists (see section 2), but only for Lua 5.1 and 5.2. mlua embeds C Lua, which complicates a wasm32 target and makes deterministic, sandboxed semantics harder to guarantee.
- **Starlark-rust** has the best fit on semantics (deterministic, freeze model, Python-like syntax familiar to agent authors), and its parser, typechecker and LSP code are reusable references. Its evaluator, however, is a recursive, frame-based interpreter over its own GC heap, not designed for mid-call suspension. Adding async suspension (LLM calls are I/O) would mean deep surgery.
- **Recommendation:** write a register- or stack-based bytecode VM in which every frame, value and closure is plain data (an arena with indices, no `Rc` pointers into native closures) and which never recurses on the Rust stack for script calls. That design is the precondition for checkpointing and async yielding. Expect 3 to 6 engineer-months for parser, compiler and VM at prototype quality, and much longer for production quality, error messages and tooling **[estimate, unverified]**.
- **Performance matters little.** Agent workloads are dominated by LLM latency of seconds per call, so interpreter speed is secondary. A slow VM is acceptable, and correctness and serializability dominate.

### Gaps
- No numeric benchmark results were extracted, because the script-bench chart is image-only.
- No source was found on whether Rune, Koto or Steel support serializing VM state. Background knowledge suggests none does.

## 2. Durable execution and serializable continuations

### Takeaway
Production durable-execution systems (Temporal, Restate, Inngest, DBOS, and Golem in the default case) almost all use **journal and replay**, not continuation serialization. They re-run deterministic code from the start and feed it recorded results from a log. Golem adds memory snapshots to bound replay time. Kedge owns its VM, so it can do both: (a) a journal of effects for replay and audit, and (b) periodic serialized VM snapshots for fast resume. Snapshots bring a versioning problem: a saved continuation is bound to a specific bytecode version.

### Cited Findings
- **Restate** records every step of execution (service calls, DB updates, timers, other side effects) together with its result. On retry, completed steps are not re-executed, and the server sits in front of services like a reverse proxy. — [Restate docs: durable execution](https://docs.restate.dev/concepts/durable_execution)
- Temporal, Restate, Inngest and DBOS all achieve durability through some form of journal replay. This requires the code to produce the same sequence of operations on replay. — [ZenML "no journal replay" post](https://www.zenml.io/blog/no-journal-replay)
- **Temporal:** Workflow code must be deterministic. LLM and tool calls go in Activities, whose results are stored in history and reused on replay. A nondeterministic call inside a Workflow causes a "non-determinism error" on replay. Activities should be idempotent and use idempotency keys, because they may be retried. — [Temporal blog: dynamic AI agents](https://temporal.io/blog/of-course-you-can-build-dynamic-ai-agents-with-temporal)
- **Golem** runs WASM components as long-lived agents with an operation log (oplog). In-memory state is rebuilt by replaying the oplog on recovery. The `Durability` wrapper checks whether execution is live or replaying and, during replay, returns the persisted result instead of re-running the call. Oplog writes cannot be turned off for durable agents, and snapshot-based recovery is the recommended fix for long logs and slow recovery. — [golem-rust durability.rs](https://docs.rs/golem-rust/1.7.7/src/golem_rust/durability.rs.html); [Golem atomic block guide](https://learn.golem.cloud/how-to-guides/rust/golem-atomic-block-rust)
- Smaller implementations use the same pattern. Effection durable-streams feeds journal entries back into a generator on restart. symbi-runtime uses a SQLite-backed append-only journal with checkpoints at phase boundaries. — [durable-streams README](https://jsr.io/@executablemd/durable-streams); [symbi-runtime journal.rs](https://docs.rs/crate/symbi-runtime/1.7.1/source/src/reasoning/journal.rs)
- **DBOS** checkpoints workflow steps into Postgres rows. **Inngest** memoizes `step.run` results and re-invokes the function, skipping completed steps. **[unverified: background knowledge]**
- **Lua persistence (Pluto and Eris):** Eris is a rewrite of Pluto for Lua 5.2, and Pluto targets 5.1. Both persist closures, upvalue relationships and suspended coroutines. Limits: C functions must sit in a "permanents" table, and userdata needs a special `__persist` metafield. As of an Oct 2025 lua-l thread there was no Lua 5.4 port. — [Eris repo](https://www.Github.com/fnuecke/eris); [Pluto wiki](https://lua-users.org/wiki/PlutoLibrary); [lua-l 2015](https://lua-users.org/lists/lua-l/2015-07/msg00377.html)
- Stackless Python could pickle tasklets, meaning running frames. Scheme `call/cc` reifies continuations but not their serialization. Unison stores code by content hash, which lets continuations and closures be serialized and shipped across nodes, because a code reference is a hash, not a mutable name. **[unverified: background knowledge]**

### Inferences
- **The hard parts are not the serialization format.** They are:
  1. **Host references.** Host objects (Python and JS callbacks, open MCP sessions, sockets) cannot be serialized. Eris's "permanents" table is the right pattern: host values must be named handles re-bound on resume.
  2. **Code versioning.** A snapshot refers to bytecode offsets. Deploying new code orphans in-flight runs. Temporal mitigates this with patching and versioning APIs, and Unison with content-addressed code. Kedge should content-hash compiled modules and keep old versions loadable.
  3. **In-flight effects at crash time.** An LLM call that was sent but not recorded must be retried (cost) or made idempotent. Exactly-once semantics are impossible, so plan for at-least-once with idempotency keys for tools.
  4. **Parallel branches.** With automatic parallelism, the checkpoint must capture multiple suspended fibers and their pending effects.
- **Recommended hybrid:**
  - The journal of effects is the source of truth, since it also provides replay, audit and tracing.
  - VM snapshots are an optimization at effect boundaries. At those points there is no native stack, which makes snapshotting much easier.
  - If the VM only snapshots at yield points (awaiting an effect), it never has to capture Rust-native frames. This is the key simplification.
- **Effort and risk:** feasible for a small team if the VM is designed for it from the start. This feature is the main reason not to reuse an existing engine.

### Gaps
- No fetched primary source covers DBOS's or Inngest's internals, or Golem's snapshot format details.
- No benchmark data was found on snapshot sizes or resume latency in comparable systems.

## 3. Deterministic replay with nondeterministic LLMs

### Takeaway
"Deterministic replay" can only mean **replaying recorded effect results**, not re-calling the LLM. Industry practice (Temporal Activities, Golem's durability wrapper, VCR-style cassettes in tests) converges on that model, and algebraic effects give the cleanest language-level shape: every nondeterministic operation (LLM call, tool call, clock, random, environment read) is an effect performed through a handler. That handler can be "live", "record" or "replay".

### Cited Findings
- Temporal's "deterministic in execution" means that, given the same recorded LLM decisions, replay produces the same path. It does not mean LLM outputs are deterministic. — [Temporal blog](https://temporal.io/blog/of-course-you-can-build-dynamic-ai-agents-with-temporal)
- Golem's durability layer intercepts host calls and in replay mode returns `read_persisted_durable_function_invocation` results instead of executing. This is the record and replay pattern at the WASM host-function boundary. — [golem-rust durability.rs](https://docs.rs/crate/golem-rust/2.0.0/source/src/durability.rs)
- Academic work describes durable-execution determinism as a "load-bearing assumption" of agent orchestration. — [arXiv 2606.17182](https://arxiv.org/pdf/2606.17182)
- Algebraic effects: Koka, OCaml 5 effect handlers and Unison abilities let a computation perform an operation whose interpretation the enclosing handler decides, including resuming the continuation later. OCaml 5's continuations are one-shot. **[unverified: background knowledge]**
- VCR (Ruby), vcrpy and Polly.js record HTTP interactions to "cassettes" for test replay. Matching on request bodies is brittle for LLM prompts that contain timestamps or IDs. **[unverified: background knowledge]**

### Inferences
- **Design basis.** In Kedge every effectful built-in should be an effect operation with a stable **effect ID**, made of a call-site ID plus a per-site sequence number. Do not key effects on the request hash. Keying on position in the deterministic program order is what Temporal does, and it is robust to prompt-template changes. Replay mismatch detection is still needed, and Temporal's non-determinism errors show it is a real day-to-day pain point.
- **Parallelism complicates replay ordering.** Effects must be journaled with logical IDs, not completion order, so a replayed run can match results to the right fibers.
- **Product angle.** A "cassette" mode gives cheap regression tests for agents, which is a strong product feature in its own right.
- **Sources of hidden nondeterminism** must be routed through effects or banned: map iteration order (use insertion-ordered maps, as Starlark does), floating point across platforms, time and random. The VM must close these off.

### Gaps
- Nothing was found on how existing agent frameworks (LangGraph checkpointers, for example) handle replay mismatch after code changes.

## 4. Capability-based security for tool permissions

### Takeaway
Two models are proven: **ambient permissions checked at the host boundary** (Deno's `--allow-net`-style flags) and **object capabilities**, where code can only use what it was handed (E language, WASI, the WASM component model). For an embedded language, the object-capability model is natural and cheap: scripts have no ambient I/O, and every tool or LLM client is a capability value the host injects, which can be attenuated (wrapped with restrictions) and passed down.

### Cited Findings
- Starlark's hermeticity in Buck2 comes from the absence of ambient I/O in the language plus remote execution for actions. — [Buck2 engineering post](https://engineering.fb.com/2023/04/06/open-source/buck2/)
- Golem builds on WASM components, where host functions are explicitly imported. — [Golem docs](https://learn.golem.cloud/how-to-guides/rust/golem-atomic-block-rust)
- Prior art in each model **[unverified: background knowledge]**:
  - **Deno:** permissions are process-wide flags (`--allow-read=path`, `--allow-net=host`) checked in the Rust ops layer, with runtime prompts.
  - **WASI preview 2 and the component model:** use typed imports (WIT), and a component cannot touch resources it was not granted.
  - **E language and Mark Miller's object-capability work:** the origin of attenuation, membranes and revocable forwarders.
  - **Austral:** encodes capabilities as linear types.

### Inferences
- **Enforcement in Kedge** should be layered:
  1. The language has no ambient authority, a Starlark-like property.
  2. Tools are capability values. The host grants them via the embedding API, and the CLI grants them via a manifest or flags in the Deno style.
  3. Attenuation built-ins (allowlist arguments, rate limits, budget-limited wrappers).
  4. MCP servers are wrapped as capabilities with per-tool allowlists.
- **Budgets** fit the same model: a budget is a capability or handler that meters effects. This is low risk because the VM owns all effect dispatch.
- **Main risk: the embedding boundary.** Host-supplied Python and JS callbacks run with full host authority, so Kedge can only constrain what scripts *ask* for, not what host tools do.

### Gaps
- No fetched sources on Deno's permission model or the WASI component model in this session. Those claims are background knowledge.

## 5. Async runtime and automatic parallelism

### Takeaway
Automatic parallelism of independent LLM and tool calls is proven in Haxl (Facebook's production data-fetching system). Haxl exploits Applicative structure to batch and run independent fetches concurrently. Kedge can do the analogous thing in two ways: statically, through dataflow analysis of independent effect calls, or dynamically, by treating each effect call as a future and blocking only when a value is used ("implicit futures" or promise pipelining). Tokio integration is straightforward if the VM is a resumable state machine, not something that blocks a thread.

### Cited Findings
- Haxl comes from "There is No Fork: An Abstraction for Efficient, Concurrent, and Concise Data Access" (Marlow, Brandy, Coens, Purdy, ICFP 2014), pages 325–337. Concurrency is implicit in Applicative `<*>`, and the system batches requests to the same source, fetches from multiple sources concurrently and caches repeated requests. It was used in a production Facebook anti-abuse service. Bulk monadic operations such as `mapM` use Applicative internally, so programmers need not write applicative code explicitly. — [Paper abstract](https://simonmar.github.io/bib/nofork-2014_abstract.html); [FB engineering blog](https://engineering.fb.com/2014/06/10/web/open-sourcing-haxl-a-library-for-haskell/)
- Rune is noted for native async support. — [pistack.xyz survey](https://www.pistack.xyz/posts/2026-11-05-rust-embedded-scripting-rhai-rune-mlua/)
- Haxl's model depends on Haskell's purity. In an impure language, reordering effects is only safe when effects are known not to conflict. **[inference]**

### Inferences
- **Feasible approach:** lazy futures. An LLM or tool call returns a pending value immediately, and the VM fiber suspends only when the value is *consumed*. Independent calls then overlap automatically, as in "auto-await" or promise pipelining (E and Cap'n Proto). Write effects, meaning tools with side effects, should default to sequential ordering unless a tool is declared pure or read-only. Otherwise auto-parallelism can reorder mutations, which is a real correctness hazard.
- **Structured concurrency:** every spawned fiber is owned by a scope, with cancellation and budget propagation. This also makes checkpointing tractable, since all live fibers are known.
- **Runtime layering:** the VM core should be runtime-agnostic, as a `poll`-style state machine, with a tokio driver for the CLI and Python and a host-driven executor for wasm and Node, where possible.

### Gaps
- No prior art was found on automatic parallelism in a language specifically for LLM calls. The closest analogues are Haxl, Dask delayed and the old LMQL/SGLang parallel-fork primitives **[unverified]**.

## 6. Bindings: PyO3, napi-rs, packaging, WASM

### Takeaway
Both binding ecosystems are mature (PyO3 plus maturin, napi-rs v3) and have been used by many shipping products, for example pydantic-core, Polars, ruff, SWC, Rolldown and Biome **[product list unverified]**. The tough spots are: (a) async interop between tokio and asyncio or the Node event loop; (b) free-threaded Python, which needs separate wheels because abi3 is unsupported; (c) WASM, where threads are needed for tokio and panics abort. Expect binding, packaging and CI work to take 25–40% of ongoing engineering effort **[estimate]**.

### Cited Findings
- **PyO3 free-threading:**
  - Support for free-threaded builds arrived in PyO3 0.23. From 0.28, modules are assumed thread-safe by default.
  - Free-threaded builds have no limited-API (abi3) equivalent, so you must ship version-specific free-threaded wheels.
  - Mutable `pyclass` borrows can raise "Already borrowed" under concurrency.
  - Code must detach from the interpreter during long-running work, or risk deadlocks during GC or `fork`.
  — [PyO3 free-threading guide](https://pyo3.rs/main/free-threading.html)
- **Asyncio on free-threaded Python:** since Python 3.14, asyncio has first-class support for free-threaded Python and supports one event loop per thread. — [Python docs: asyncio and free-threading](https://docs.python.org/ko/3.14/library/asyncio-threading.html)
- **pyo3-async-runtimes** (successor to pyo3-asyncio) bridges tokio and asyncio, supporting Python 3.9+ and running Python async code on the default asyncio loop. No source confirmed free-threaded support. — [pyo3-async-runtimes](https://docs.rs/pyo3-async-runtimes/); [Debian README 0.25](https://sources.debian.org/src/rust-pyo3-async-runtimes/0.25.0-1/README.md)
- **napi-rs v3** was announced in July 2025. With `wasm32-wasip1-threads`, Rust code using `std::thread` and tokio runs in the browser unmodified. On threadless `wasm32-wasip1`, `spawn` and `spawn_blocking` panic, so a custom runtime is needed. Shipped WASI targets are `panic=abort`, so a panicking async function can trap before its JS promise settles. Later 3.x releases added a MultiThread tokio flavor on the threads target. — [napi-rs v3 announcement](https://napi.rs/blog/announce-v3); [napi-rs WebAssembly docs](https://napi.rs/docs/concepts/webassembly); [napi-rs async runtime](https://napi.rs/docs/concepts/async-runtime); [napi changelog](https://napi.rs/changelog/napi)
- **maturin** builds manylinux, musllinux, macOS and Windows wheels and integrates with cibuildwheel and GitHub Actions. The napi-rs CLI generates per-platform npm packages with optionalDependencies. **[unverified: background knowledge]**

### Inferences
- **Async interop design:** the VM should not own a tokio runtime when embedded. Expose an async API where each effect is handed to the *host* to execute (Python coroutine, JS promise) with a "resume with result" call. This avoids cross-runtime waker headaches. tokio is used only inside the Rust-native tool and LLM client paths and in the CLI.
- **Browser and edge:** `wasm32-wasip1-threads` needs SharedArrayBuffer and COOP/COEP headers in browsers **[unverified]**. Edge runtimes (Cloudflare Workers) typically lack threads, so design the core to run on a single-threaded host-driven executor.
- **Wheel matrix:** about 5 OS/arch targets × (abi3 + each free-threaded CPython minor version), plus npm per-platform packages and wasm. This is a meaningful but well-trodden CI burden.

### Gaps
- No issue-tracker evidence was gathered on real-world tokio–asyncio deadlocks or performance.
- Free-threaded support in pyo3-async-runtimes is unconfirmed.

## 7. Typed LLM output

### Takeaway
Two complementary strategies are proven. **Provider-side constrained decoding** uses JSON Schema compiled to a grammar (OpenAI Structured Outputs, Gemini response schema, and Anthropic structured outputs, which **[unverified]** launched around late 2025). **Client-side tolerant parsing** is exemplified by BAML's Schema-Aligned Parsing (SAP). Kedge should support both: generate JSON Schema from Kedge types for providers that support it, and fall back to a SAP-like coercing parser plus validation and retry.

### Cited Findings
- **JSONSchemaBench** evaluates the constrained-decoding frameworks Guidance, Outlines, llama.cpp, XGrammar, OpenAI and Gemini. It finds that constrained decoding can speed generation by up to 50% and that coverage of JSON Schema features varies across frameworks. — [arXiv 2501.10868](https://arxiv.org/abs/2501.10868v2)
- OpenAI converts the supplied schema into a context-free grammar for constrained decoding. This comes from a community forum thread quoting OpenAI. — [OpenAI community forum](https://community.openai.com/t/structured-outputs-deep-dive/930169/39)
- **BAML SAP** replaces strict JSON parsing with a tolerant parser that uses custom edit-distance algorithms to coerce imperfect output into the schema. BoundaryML reports SOTA on BFCL for every model it tested using prompting plus SAP, for example gpt-4o at 93% (SAP) vs 87.4% (native function calling). These are **vendor-reported numbers on older models, and some benchmark assertions were not adjusted**. — [BoundaryML SAP blog](https://www.boundaryml.com/blog/schema-aligned-parsing); [BoundaryML BFCL blog](https://boundaryml.com/blog/sota-function-calling); caveat noted by [Effloow](https://effloow.com/articles/baml-typesafe-structured-outputs-schema-gateway-2026)
- No independent replication of SAP results was found. — [same search; ExtractBench arXiv 2602.12247 does not test SAP](https://arxiv.org/html/2602.12247)

### Inferences
- **The type system must map cleanly to JSON Schema.** That means records, enums, optional fields, unions and lists, and avoiding features providers don't support, such as recursive schemas or some union forms, which vary by provider.
- **BAML is the closest direct competitor/prior art.** It is a DSL with a Rust compiler and runtime, typed LLM functions and Python/TS bindings. The architecture is validated, but Kedge would overlap with it in this area.
- **Typed output and replay:** journal the raw LLM response *and* the parsed value, so parser changes don't break replay.

### Gaps
- The Anthropic and Gemini structured-output feature details were not retrieved in this session.
- The current BAML licensing and runtime architecture were not fetched.

## 8. Estimated effort: comparable projects

### Takeaway
New languages take years to reach a usable 1.0, even with narrow scope. Gleam took about 8 years with a very small core team. Kedge's scope (language + VM + durable runtime + 3 hosts + MCP + typed LLM) is broader than any single comparable project. A credible small-team (2–4 engineers) plan is a usable alpha in 6–9 months by narrowing the scope, and 2–3 years to a stable 1.0 **[estimate]**.

### Cited Findings
- **Gleam:** Gleam 1.0 was announced in March 2024, created by Louis Pilfold. The release covered the compiler, build tool, package manager, formatter and language server. As of Oct 2026 Gleam is at 1.19.2, with minor releases every 1–3 months. — [Gleam v1 announcement](https://gleam.run/news/gleam-version-1/); [InfoWorld](https://www.infoworld.com/article/2336354/gleam-language-available-in-first-stable-release.html); [endoflife.date](https://endoflife.date/gleam). Gleam began around 2016, so 1.0 took about 8 years **[start date unverified: background knowledge]**.
- **Rhai:** official 1.0 is noted on the GitHub releases page, with a later 1.0.3 yanked. — [Rhai releases](https://de.github.com/rhaiscript/rhai/releases?page=4). It was forked from Jonathan Turner's 2016 project, and 1.0 came around mid-2021, about 5 years **[unverified]**. Current version is 1.26.1. — [script-bench-rs](https://github.com/khvzak/script-bench-rs)
- **Starlark-rust:** started by Google about 2018. Meta took it over and announced it in April 2021. It remains 0.x (0.14 on docs.rs) despite heavy production use in Buck2. — [Meta blog](https://developers.facebook.com/blog/post/2021/04/08/rust-starlark-library/); [docs.rs starlark 0.14.1](https://docs.rs/crate/starlark/0.14.1/source/BUCK)
- **BAML:** BoundaryML (YC-backed, small team) has developed BAML since about 2023 and is still pre-1.0 (0.x versions). **[unverified: background knowledge]**
- **Restate and Golem:** each is backed by a venture-funded company with teams of roughly 10–30 engineers, and each spent 2+ years before GA. **[unverified]**

### Inferences
- **Risk ranking for a small team** (highest first):
  1. Durable snapshot plus code versioning semantics.
  2. Async interop across 3 hosts plus WASM.
  3. Auto-parallelism correctness with side-effecting tools.
  4. Language design and tooling (LSP, error messages, debugger), the long tail that dominates Gleam-style timelines.
  5. Typed LLM and MCP client: the lowest risk, since good Rust crates and specs exist.
- **De-risking strategy:**
  - Ship the runtime-first features (journal, replay, budgets, capabilities) as a library before perfecting the language.
  - Use Starlark-like Python syntax to reduce design churn.
  - Defer the browser/WASM target.
  - Snapshot only at effect yield points.
  - Make the journal the source of truth.

### Gaps
- No precise team-size or timeline data was fetched for BAML, Restate, Golem or Rhai. Those figures are background knowledge or estimates.
