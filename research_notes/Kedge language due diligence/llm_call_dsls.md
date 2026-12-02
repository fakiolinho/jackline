# Typed / Structured LLM-Call Languages and DSLs: Competitive Landscape for Kedge (as of 2 Dec 2026)

Kedge's planned differentiators, abbreviated in the matrix: **DUR** durable/resumable runs, **REP** deterministic replay, **BUD** runtime-enforced cost/time/token budgets, **CAP** capability-based tool permissions, **TYP** typed LLM calls, **PAR** automatic parallelism of LLM/tool calls, **MCP** MCP tools as first-class, **EVT** built-in evals/tracing, plus **EMB** Rust core embeddable in Python/TS.

Unless another source is cited, the GitHub stars, last push and release dates below come from the GitHub API (`gh api repos/...`), queried 2 Dec 2026. PyPI 30-day downloads come from the pypistats.org "recent" API and npm figures from api.npmjs.org (Nov 2026), both queried the same day.

## For each project: what it is, its maturity and adoption, and which Kedge differentiators it already covers

### Takeaway
None of the projects ships all of Kedge's differentiators today. **BAML** is closest in shape: a Rust-core VM with green-thread concurrency and built-in tests and observability, embedded through generated SDKs for Python, TS and other languages. Its durable execution is still an **open PR**, and it has no enforced budgets, no capability permissions and no MCP support. **AINL** is a small single-author project that already has enforced budgets and capability tiers. **Jac** has typed LLM calls, persistence and compiler-driven optimization. **Weft** (Rust, delegates durability to Restate) is a new entrant to watch. Typed LLM calls are commodity: every project and library below has them.

### Feature matrix (Y = shipped, P = partial/prototype, N = not found)

| Project | DUR | REP | BUD | CAP | TYP | PAR | MCP | EVT | EMB (Rust core, host embedding) |
|---|---|---|---|---|---|---|---|---|---|
| BAML | P (open PR #4956) | P (execution "recordings", unverified) | N | N (sandboxes only proposed) | Y | P (explicit `spawn`, not automatic) | N | Y | Y (Rust; generated SDKs for Py/TS/Go/C#/Java/Ruby) |
| Jac / byLLM | P (graph persistence, not run resumption) | N | N | P (per-user graph `grant` only) | Y | P (parallel walkers; compiler-driven speculative execution, research) | P (MCP server for authoring Jac, not as tool source) | N found | P (own native binary; C ABI export; compiles to Py bytecode/JS) |
| AINL | N found | P (deterministic graph + JSONL trace; no replay described) | Y (steps/adapter calls/time caps) | Y (adapter privilege tiers, allowlists) | P | N found | P (MCP server exposing AINL) | P (traces, audit log, "fitness reports") | N (Python; HTTP runner/MCP) |
| Weft | Y (via Restate) | N found | N found | N found | Y (graph types checked at compile time) | N found | N found | N found | P (Rust, but node-graph/dashboard rather than embeddable library) |
| IBM PDL | N | N | N | N | Y (JSON Schema/types on blocks) | N found | N found | P (trace + live explorer UI) | N (Python interpreter; YAML) |
| Microsoft POML | N | N | N | N | P (output schema) | N | N | N | N (TS/Python SDK; markup) |
| LMQL | N | N | P (token/length constraints only) | N | Y (constrained decoding) | P (async/batched queries) | N | N | N (Python) |
| Guidance | N | N | N | N | Y (grammar-constrained decoding) | N | N | N | P (llguidance Rust core for constraint engine) |
| DSPy | N | N | N | N | Y (Signatures) | P (`batch`/`Parallel` module) | P (tool conversion) | Y (Evaluate, optimizers; MLflow tracing) | N (Python) |
| Instructor / Marvin / Mirascope | N | N | N | N | Y | N (user's asyncio) | P (Marvin via Pydantic AI) | N/P | N (Python libraries) |

### Cited Findings

**BAML (BoundaryML / Boundary)**
- README tagline (Dec 2026): "BAML is the programming language for agents." It claims TypeScript-like syntax, a "type system like Rust", types that persist at runtime, typed and statically analyzed errors, "green threads, and colorless concurrency like Go", a "Built-in tests / eval framework", a "Built-in stdlib for agents", and that it "can be run standalone or adopt incrementally (you can call a BAML function from TS, Py, Go, C#, Java, etc)". Install is `brew install baml; baml agent install; baml init`. — [BAML README](https://github.com/BoundaryML/baml)
- Repo: 9,615 stars, 528 forks, Apache-2.0, primary language Rust, last push 2 Dec 2026, 421 open issues. — [GitHub](https://github.com/BoundaryML/baml)
- Release cadence is very high. Since Nov 2026 a new `baml-language-*` toolchain line has shipped 0.24.0 (5 Nov), 0.25.0–0.25.2 (6 Nov) and 0.26.0 (21 Nov 2026), with nightlies through 28 Nov. A separate `baml-wrapper` line is at 0.4.0 (13 Nov). The legacy `baml-py` line is at 0.226.3 (28 Oct 2026). — [GitHub releases](https://github.com/BoundaryML/baml/releases)
- Downloads: baml-py had 540,977 PyPI downloads in the last month, and `@boundaryml/baml` had 1,663,460 npm downloads in Nov 2026. — [pypistats](https://pypistats.org/packages/baml-py), [npm](https://www.npmjs.com/package/@boundaryml/baml)
- Explore page (features):
  - AI functions declare the client inline (`client: anthropic.Client.new(model = ...)`) and can return union types (`-> Answer | FollowUp`).
  - Tools are plain BAML functions documented with `///` comments.
  - `match` must be exhaustive, checked by `baml check`, and errors are typed (`throws never`).
  - Concurrency is explicit: `spawn { ... }` and `baml.future.all(jobs)`.
  - Tests live inline (`test`, `testset`), and the CLI has `baml test`/`baml check` plus a GitHub Action.
  - Observability is on by default, with traces sent to "Boundary Cloud" or kept in local SQLite. The CLI adds `baml query`, `baml alerts` and `baml dashboard`. Vendor benchmarks claim about 32 ns per observed function versus 186–9,288 ns for OTel setups.
  - The page says the runtime is "A virtual machine that runs anywhere".
  - Durable execution is labelled a prototype ("Pause a run on one machine and pick it up on another").
  - Sandboxes are "Proposed" (BEP-063). Feature flags are in design and formal verification in research.
  - The page does not mention MCP or enforced budgets.
  
  — [boundaryml.com/explore](https://www.boundaryml.com/explore)
- PR #4956, "Durable BAML functions: pause a running program, resume it anywhere", was opened 21 Sep 2026 and is still **open/unmerged** as of 2 Dec 2026. PR #5218, "ahead-of-time Rust backend" (compiler emits Rust), was **closed** without merging. — [PR #4956](https://github.com/BoundaryML/baml/pull/4956), [PR #5218](https://github.com/BoundaryML/baml/pull/5218)
- Active PR #5751, "Make every recording file self-contained (recording minor 17)", suggests a run-recording format exists. Its scope (debug recordings vs deterministic replay) is unverified. — [GitHub issues list](https://github.com/BoundaryML/baml/issues)
- MCP: issue #1920, "When developing an Agent with BAML, how to integrate the MCP server?", has been open since May 2025. I found no shipped MCP support. — [Issue #1920](https://github.com/BoundaryML/baml/issues/1920)
- Earlier "Workflows" tech preview (2025) told users not to use workflow features in production. — [BoundaryML blog: Workflows](https://boundaryml.com/blog/workflows)
- Go package README: "an agent is a while loop that calls a Chat BAML Function with some state"; Go module v0.223.0 published June 2026. — [pkg.go.dev](https://pkg.go.dev/github.com/boundaryml/baml)
- Third-party framing (Sep 2026 landscape doc): BAML guarantees types at the LLM boundary, "not workflow state, invariants or durability". — [cognitive-fab/poly landscape doc](https://github.com/cognitive-fab/poly/blob/main/docs/research/landscape-2026-09.md)
- Company: Boundary, YC W23, Seattle, WA (per README footer). The seed amount is **undisclosed or unverified**: one directory lists an undisclosed YC-led seed (Mar 2023), another $130k plus Basis Set Ventures. I found no primary announcement of a priced round. — [YC page](https://ycombinator.com/companies/boundary), [neuronfeed](https://neuronfeed.com/funding/601), [getclera](https://map.getclera.com/company/boundary)

**Jac / byLLM / Meaning-Typed Programming (Jaseci Labs, Univ. of Michigan, Jason Mars)**
- Jac is "a Python-like language for building agents". One self-contained `jac` binary compiles to Python bytecode, JavaScript and native code. The README says the compiler and runtime (about 190k LOC) are written in Jac and bundle CPython 3.14, Bun and LLVM 22.
  - Typed LLM call: `def assess(ticket: str) -> Priority by llm();`, where the prompt is built from the name, types and optional `sem` annotations. Providers go through LiteLLM.
  - Persistence: anything reachable from `root` persists, with per-user isolated graphs and explicit `grant` for sharing.
  - Deployment: `jac scale deploy` provisions Kubernetes with Redis and MongoDB.
  - Interop: direct imports of PyPI and npm packages, and C-ABI export of `:pub` functions.
  - `jac mcp` is an MCP server that helps assistants write Jac.
  
  — [Jac README](https://raw.githubusercontent.com/jaseci-labs/jac/main/README.md)
- Repo `jaseci-labs/jac`: 954 stars, 390 forks, MIT, last push 1 Dec 2026. Releases v0.40.0 (17 Nov, "native `jac` binary"), v0.40.1, v0.40.2 and v0.40.3 (1 Dec 2026) show a weekly cadence. — [GitHub releases](https://github.com/jaseci-labs/jac/releases)
- PyPI is stale and small: `jaclang` 0.16.7 (19 Jun 2026) had 1,702 downloads last month, and `byllm` 0.6.19 (30 Jun 2026) had 1,127. Inferred: distribution has moved to the native binary installer. — [PyPI byllm](https://pypi.org/project/byllm/), [pypistats](https://pypistats.org/packages/jaclang)
- Academic work:
  - The MTP paper was published at OOPSLA2 2025 (Article 314). — [arXiv 2405.08965](https://arxiv.org/abs/2405.08965v5)
  - New paper (16 Nov 2026), "Agent-Native by Design: A Programming Language for Agentic Applications". It covers `visit ... by llm()` model-guided routing, compiler and runtime dependency analysis, speculative execution and service partitioning "without code changes". — [arXiv 2611.21298](https://arxiv.org/abs/2611.21298)
- The Register (23 Oct 2026) covered Mars's All Things Open 2026 talk:
  - It says Jac uses LLVM for "Rust-style borrow checking", has an "eject" to TS/Python/C, and runs walkers that traverse graphs in parallel.
  - It names users GraphClaw, Skooch and Tobu.
  - The talk's evidence was one demo against LangGraph, and the article notes adoption "remains to be seen".
  
  — [The Register](https://www.theregister.com/a/5305110)

**AINL (AI Native Lang, `sbhooley/ainativelang`)**
- AINL is a compact graph-canonical workflow language (`.ainl` files) that compiles to a deterministic graph IR. The PyPI page says the LLM is "a bounded reasoning component, not the controller".
  - Budgets: runs have default ceilings `max_steps`, `max_adapter_calls` and `max_time_ms`. Callers can tighten them but not widen them, and per-workspace limits live in `ainl_mcp_limits.json`.
  - Capabilities: named security profiles with adapter allowlists, and privilege tiers (pure, local_state, network, operator_sensitive). Forbidden adapters return 403. The project disclaims container or network isolation.
  - MCP: an `ainl-mcp` server.
  - Tracing: JSONL traces (`--trace-jsonl`).
  - Output targets: LangGraph, Temporal and FastAPI.
  - License: Apache-2.0, open-core (enterprise policy packs are paid).
  
  — [PyPI ainativelang](https://pypi.org/project/ainativelang/)
- Described as an "AI-led co-development project, human-initiated by Steven Hooley". No company is named. — [PyPI 1.3.1](https://pypi.org/project/ainativelang/1.3.1/)
- Stats: 597 stars, 19 forks, last push 8 Nov 2026. PyPI latest is 1.8.4 (8 Nov 2026), with 666 downloads last month. The last GitHub release is v1.8.0 (27 Apr 2026). Recent versions added Solana and prediction-market adapters. — [GitHub](https://github.com/sbhooley/ainativelang), [pypistats](https://pypistats.org/packages/ainativelang)
- Performance and token-saving claims come only from the project's own pages and are **unverified**.

**Weft (WeaveMindAI) — newly discovered**
- "Open-source programming language built from scratch for AI systems".
  - LLM calls and human-in-the-loop waits are language primitives.
  - The compiler, type system and executor are written in Rust.
  - Durable execution is delegated to **Restate** (resumes after crashes, and approvals can wait days).
  - Programs are compile-time type-checked graphs (generics, unions, null propagation).
  - License: "O'Saasy" (MIT with a SaaS restriction).
  - The author calls it early, "a foundation to build on, not a finished product".
  
  — [Luca Berton blog, 18 Apr 2026](https://lucaberton.com/blog/weft-programming-language-ai-agents-durable-execution/)
- Repo: 2,026 stars, created 15 Apr 2026, last push 26 Nov 2026. The only release is a rolling "latest" (22 Sep 2026). — [GitHub WeaveMindAI/weft](https://github.com/WeaveMindAI/weft)

**IBM Prompt Declaration Language (PDL)**
- A declarative YAML language for "reliable, composable LLM prompts". It runs stand-alone or from a Python SDK, and the paper was presented at ICML 2025. — [GitHub](https://github.com/IBM/prompt-declaration-language), [arXiv 2410.19135](https://www.arxiv.org/pdf/2410.19135), [ICML 2025](https://icml.cc/virtual/2025/49862)
- Stats: 318 stars, Apache-2.0, last push 1 Dec 2026, latest release v0.9.3 (26 Feb 2026, no release in 9 months). PyPI had 1,565 downloads last month. The releases page mentions block retry, a PDL optimizer and `parse_dict`. — [GitHub releases](https://github.com/IBM/prompt-declaration-language/releases), [pypistats](https://pypistats.org/packages/prompt-declaration-language)

**Microsoft POML (Prompt Orchestration Markup Language)**
- Stats: 4,969 stars, MIT, primary language TypeScript. The last release is v0.0.8 (25 Aug 2025) and the last push 14 Jan 2026, so it looks stalled. PyPI `poml` had 24,988 downloads last month and npm `pomljs` 1,711 in Nov 2026. — [GitHub](https://github.com/microsoft/poml), [pypistats](https://pypistats.org/packages/poml)
- POML is HTML/XML-like prompt markup with components, styling and a VS Code extension. It structures prompts rather than acting as a programming language. (Characterization from prior knowledge; **not re-verified this session**.)

**LMQL (ETH Zurich SRI Lab)**
- Stats: 4,230 stars, Apache-2.0. The last release is v0.7.3 (14 Oct 2023) and the last push 22 May 2025, so it is effectively dormant. PyPI had 882 downloads last month. — [GitHub](https://github.com/eth-sri/lmql), [pypistats](https://pypistats.org/packages/lmql)
- LMQL is a Python-embedded query language with constraint-guided decoding. (PLDI 2023 origin is from prior knowledge, **not re-verified**.)

**Guidance (guidance-ai, originally Microsoft)**
- Stats: 21,832 stars, MIT. The latest GitHub release is 0.3.2 (18 Mar 2026) and the last push 21 May 2026, so cadence has slowed sharply. PyPI had 16,555 downloads last month. 0.3.2 updated llguidance to 1.6.1. — [GitHub](https://github.com/guidance-ai/guidance), [release 0.3.2](https://github.com/guidance-ai/guidance/releases/tag/0.3.2)
- Its Rust constraint engine `guidance-ai/llguidance` has 927 stars and a last push of 18 Nov 2026. It is still active as infrastructure even as the Python front end slows. — [GitHub llguidance](https://github.com/guidance-ai/llguidance)

**DSPy (Stanford NLP), as a programming model**
- Stats: 39,338 stars, 3,574 forks, MIT, last push 1 Dec 2026. Releases: 3.4.0 (25 Sep), 3.4.1 (12 Oct) and 3.5.0 (10 Nov 2026), about monthly. PyPI had 6,853,265 downloads last month. — [GitHub](https://github.com/stanfordnlp/dspy), [pypistats](https://pypistats.org/packages/dspy)
- DSPy 3.5 release notes:
  - RLM, Flex and GEPA graduate from experimental.
  - ReActV2 becomes `dspy.ReAct`, with structured History and a typed `submit` tool.
  - Tools can return images and files.
  - RLM can save and reload conversation History but "does not restore live interpreter variables", so this is not durable execution.
  - LiteLLM and OpenAI become optional in favor of a lightweight "lm15" engine.
  
  — [DSPy 3.5.0 release](https://github.com/stanfordnlp/dspy/releases/tag/3.5.0)

**Typed-LLM libraries (non-language alternative)**
- Instructor (567-labs): 14,165 stars, MIT, v1.18.0 (26 Nov 2026), 10,547,081 PyPI downloads last month. It has the highest raw usage of any project in this set. — [GitHub](https://github.com/567-labs/instructor), [pypistats](https://pypistats.org/packages/instructor)
- Marvin (PrefectHQ): 6,205 stars, Apache-2.0. Releases v3.3.0 (20 Nov), v3.3.1 and v3.3.2 (1 Dec 2026), and 23,441 PyPI downloads last month. Marvin 3 is built on Pydantic AI (prior knowledge, **not re-verified**). — [GitHub](https://github.com/PrefectHQ/marvin)
- Mirascope: 1,538 stars, MIT, v2.8.2 (22 Oct 2026), 18,144 PyPI downloads last month. — [GitHub](https://github.com/Mirascope/mirascope)
- Durability is consolidating in libraries and engines rather than languages: LangGraph integrates nine durable engines, including Temporal, DBOS, Prefect, Restate and AWS Lambda. — [Diagrid, AI Agent Frameworks 2026](https://www.diagrid.io/blog/ai-agent-frameworks)

### Inferences
- Kedge's clearest white space is the combination of **BUD + CAP + REP** inside a typed, embeddable language. Only AINL has budgets and capability tiers, and it is a tiny single-author DSL without typed-language ergonomics. No project ships deterministic replay as a language guarantee.
- "Typed LLM call" alone is not a differentiator. Instructor (10.5M downloads/month) and DSPy (6.9M) dominate that mindshare as plain libraries.
- Automatic parallelism (as opposed to explicit `spawn`/`asyncio`) is mostly claimed at research level (Jac's compiler-driven speculative execution, and arXiv work such as LazyAgent). It is not shipped as a mainstream feature.
- MCP as a *tool source* in the language is absent from all of the languages. Jac and AINL only expose themselves *as* MCP servers.

### Gaps
- I could not confirm BAML's exact Rust runtime embedding mechanics (C bridge vs native modules) beyond the "C bridge" mention in PR #5033 (Sorbet-typed Ruby SDK via C bridge).
- I could not determine whether BAML's "recording" files support deterministic replay.
- Download stats for the new BAML toolchain distribution (brew) are unavailable.
- Jaseci Labs funding: none found.
- AINL release dates per version are inconsistent between PyPI and GitHub.

## Which is the closest competitor, and how fast is it moving?

### Takeaway
**BAML is the closest and fastest-moving competitor.** It has explicitly rebranded from a "prompting language" to "the programming language for agents". It ships a Rust VM, green-thread concurrency, built-in tests, always-on tracing with a paid cloud, and SDKs across many host languages. It shipped about three toolchain minor versions plus nightlies in November 2026 alone, and has a durable-execution PR in flight. **Jac** is a second, academically backed competitor (weekly releases, a new arXiv paper in Nov 2026) but has far smaller adoption. **Weft** is a fast-growing Rust newcomer (about 2k stars in about 7.5 months) that already has durability via Restate.

### Cited Findings
- BAML release cadence: baml-language 0.24.0 (5 Nov), 0.25.0/0.25.1/0.25.2 (6 Nov) and 0.26.0 (21 Nov 2026), plus near-daily nightlies (20, 26 and 27 Nov). — [GitHub releases](https://github.com/BoundaryML/baml/releases)
- BAML roadmap items seen on its site:
  - Durable execution prototype (PR #4956, open since 21 Sep 2026).
  - Interpret/compile dual mode (PR #5218, closed).
  - Sandboxes (BEP-063, proposed).
  - Feature flags (design) and formal verification (research).
  - An early-access event dated "Thu, Dec 3" (likely 3 Dec 2026, **unverified year**).
  
  — [boundaryml.com/explore](https://www.boundaryml.com/explore), [PR #4956](https://github.com/BoundaryML/baml/pull/4956)
- BAML community issues show a broad SDK push: Sorbet/Ruby SDK via C bridge (#5033), multiple SDK runtime registrations (#4754), TOON output format (#3990), and Azure Entra ID auth (#3250). — [GitHub issues](https://github.com/BoundaryML/baml/issues)
- BAML funding: YC W23 seed, amount undisclosed or conflicting. No Series A found. — [YC](https://ycombinator.com/companies/boundary), [neuronfeed](https://neuronfeed.com/funding/601)
- Jac: weekly releases v0.40.0–v0.40.3 (17 Nov–1 Dec 2026), arXiv 2611.21298 (16 Nov 2026), and a Register feature (23 Oct 2026). — [GitHub](https://github.com/jaseci-labs/jac/releases), [arXiv](https://arxiv.org/abs/2611.21298), [The Register](https://www.theregister.com/a/5305110)
- Weft: created 15 Apr 2026, 2,026 stars by 2 Dec 2026, last push 26 Nov 2026. — [GitHub](https://github.com/WeaveMindAI/weft)

### Inferences
- If BAML merges durable execution (PR #4956) and adds sandboxes/capabilities, it will overlap with roughly 5 of Kedge's 9 pillars (TYP, EVT, EMB, DUR, partial PAR). Its gaps would then be budgets, capability permissions, MCP and automatic (vs explicit) parallelism.
- BAML's distribution moat is real. Its npm downloads (about 1.66M/month) exceed its PyPI downloads (about 0.54M/month), which suggests strong TS adoption, a market Kedge also targets.
- Moving from codegen-plus-library to a full language with its own VM, IDE and CLI raises BAML's switching costs. It also risks alienating users who adopted BAML only for structured extraction. That is a possible wedge for Kedge, though not verified via user sentiment.

### Gaps
- I found no BAML funding amount from a primary source.
- I found no public BAML roadmap document. Inferences come from the explore page and PRs.
- I did not verify whether the "Dec 3" early-access event is a commercial launch (for example a paid Boundary Cloud GA).

## What do users praise and complain about?

### Takeaway
Sentiment evidence was **thin** in this session. Searches surfaced mostly vendor docs and blog posts, and I found no substantive HN or Reddit threads for 2026. Recurring themes from available sources:
- **Praise for BAML:** schema-aligned parsing of malformed JSON, the prompt playground and tests, and multi-language codegen.
- **Concerns about BAML:** learning a new DSL plus codegen step, and missing MCP integration (open since 2025).
- **Jac:** novelty with limited independent validation.
- **Dormant and stalling projects** (LMQL, POML, Guidance): abandonment risk.

### Cited Findings
- Medium (comparative): BAML is "a language-level abstraction with its own syntax, its own code generator, and its own parsing engine". This is the core trade-off users weigh against Pydantic-based libraries. — [Medium, Raj Kundalia](https://medium.com/@rajkundalia/how-baml-brings-engineering-discipline-to-llm-powered-systems-983c06d31bf8)
- Gradient Flow argues the DSL is a strength (faster iteration, lower costs). — [Gradient Flow](https://gradientflow.substack.com/p/structured-prompt-engineering-made), [Gradient Flow 2](https://gradientflow.com/faster-iteration-lower-costs-bamls-impact-on-ai-projects/)
- Dev.to comparison: Pydantic-based tools validate at runtime, while BAML is compile-time oriented. — [Dev.to](https://dev.to/rosgluk/baml-vs-instructor-structured-llm-outputs-2p2b)
- BAML issue complaints visible on GitHub:
  - MCP integration request open since May 2025 (#1920).
  - "baml-cli generate supports ES Module" (#1213, 23 comments).
  - JSON schema support for dynamic types (#771, open since Jul 2024).
  - A nightly regression in which `baml check` reported 11 stdlib warnings on any project (#5075, closed).
  
  This points to churn from the fast-moving language rewrite. — [GitHub issues](https://github.com/BoundaryML/baml/issues)
- Jac: The Register notes that the main evidence is Mars's own demo, and that adoption "remains to be seen". — [The Register](https://www.theregister.com/a/5305110)
- Weft: the reviewer says library-based approaches are probably the pragmatic choice "until Weft's ecosystem matures". — [Luca Berton](https://lucaberton.com/blog/weft-programming-language-ai-agents-durable-execution/)
- Third-party analysis: BAML's guarantees stop at the LLM boundary, with no workflow-state invariants or durability. — [cognitive-fab/poly landscape](https://github.com/cognitive-fab/poly/blob/main/docs/research/landscape-2026-09.md)

### Inferences
- The DSL-vs-library debate is the main adoption friction for every language here, Kedge included. Embedding into Python and TS with incremental adoption is table stakes (BAML already markets "adopt incrementally").
- Dormancy of LMQL, POML and the PDL/Guidance front ends suggests that prompt-templating DSLs without a runtime value proposition (durability, observability) have failed to retain momentum.

### Gaps
- I found no HN or Reddit threads with substantive 2026 user sentiment on BAML, Jac, AINL or Weft. A direct search on hn.algolia.com and r/LocalLLaMA / r/LLMDevs is recommended.
- I found no independent reviews of AINL. Its claims are self-reported only.
- I did not collect user sentiment on DSPy, Guidance or Instructor in this session.
