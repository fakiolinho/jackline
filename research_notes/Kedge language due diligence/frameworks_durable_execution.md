# Agent Frameworks and Durable-Execution Platforms vs. Kedge's Planned Differentiators

Research date: 2026-12-02. Scope: libraries and platforms (not languages) that overlap Kedge's planned differentiators: (a) durable/resumable runs and deterministic replay, (b) runtime-enforced cost/time/token budgets, (c) capability-based tool permissions, (d) typed LLM calls, (e) automatic parallelism of LLM/tool calls, (f) first-class MCP tools, (g) built-in evals/tracing.

Method note: About 17 web searches and fetches. Most facts come from search-result summaries of official docs, not from full page reads. Items marked **[unverified]** come from my background knowledge (cutoff mid-2026) or from secondary or vendor-only sources, so check them before quoting.

---

## Q1. Rust agent frameworks: features, adoption, backing, performance (incl. the 2026 AutoAgents benchmark)

### Takeaway
The Rust agent ecosystem is real but small. Rig (about 8.7k stars) is the de facto leader, and AutoAgents (Liquidos AI) is the most feature-ambitious, with Ractor actors, WASM-sandboxed tools and OTel. Neither offers durable execution, deterministic replay or budget enforcement. The 2026 "Rust is faster" benchmark is self-published by AutoAgents. It shows large memory and cold-start wins, but latency is dominated by the LLM round-trip, so end-to-end latency differs little except against LangGraph.

### Cited Findings
- **Rig (0xPlaygrounds):** about 8.7k GitHub stars and 974 forks per Star History, as of September 2026. An older undated listing gives about 7.9k. It ships as `rig-core` plus a `rig` facade crate, with versions up to 0.36 and 0.37 on docs.rs. The README names Coral Protocol, Neon, Nethermind's NINE engine and the Listen app as users. — [Star History](https://www.star-history.com/0xplaygrounds/rig); [dev.co](https://dev.co/ai/frameworks/rig); [docs.rs rig 0.37.0](https://docs.rs/crate/rig/0.37.0/source/README.md); [Rig README](https://raw.githubusercontent.com/0xPlaygrounds/rig/main/README.md)
- I found no crates.io download counts for Rig. — (gap)
- **AutoAgents (liquidos-ai):** a Rust multi-agent framework built on the Ractor actor framework. Its features are:
  - provider-agnostic models (OpenAI, Anthropic, Ollama, local)
  - ReAct and CoT executors
  - OpenTelemetry tracing and metrics
  - Qdrant memory
  - a toolkit crate
  - **sandboxed tool execution via Wasmtime** (opt-in `wasmtime` feature)
  - native, browser-WASM and server targets

  Versions on docs.rs run 0.2.4 to 0.4.0. — [docs.rs autoagents](https://docs.rs/crate/autoagents); [deepwiki AutoAgents](https://deepwiki.com/liquidos-ai/AutoAgents); [Rust users forum showcase](https://users.rust-lang.org/t/showcase-autoagents-rust-runtime-for-safe-production-ai-agents-edge-cloud/138073); [AutoAgents docs](https://liquidos-ai.github.io/AutoAgents/)
- **The 2026 AutoAgents benchmark (Sai Vishwak, DEV Community, Feb 18, 2026):**
  - **Task:** a single-step ReAct agent with one tool call that parses a parquet file and computes average trip duration.
  - **Load:** 50 requests at concurrency 10, limited by TPM.
  - **Setup:** same machine for all runs, no CPU pinning, hardware not disclosed.
  - **Model:** inconsistent within the post. The setup section says gpt-5.1 and the limitations section says gpt-4o-mini.
  - **Code and raw JSON:** github.com/liquidos-ai/autoagents-bench. — [DEV post](https://dev.to/saivishwak/benchmarking-ai-agent-frameworks-in-2026-autoagents-rust-vs-langchain-langgraph-llamaindex-338f)
- **Benchmark results** (average latency, P95, throughput, peak RSS, CPU, cold start):

  | Framework | Avg latency | P95 | Throughput | Peak RSS | CPU | Cold start |
  |---|---|---|---|---|---|---|
  | AutoAgents | 5,714 ms | 9,652 ms | 4.97 rps | 1,046 MB | 29.2% | 4 ms |
  | Rig | 6,065 ms | 10,131 ms | 4.44 rps | 1,019 MB | 24.3% | 4 ms |
  | LangChain | 6,046 ms | 10,209 ms | 4.26 rps | 5,706 MB | 64.0% | 62 ms |
  | PydanticAI | 6,592 ms | 11,311 ms | 4.15 rps | 4,875 MB | 53.9% | 56 ms |
  | LlamaIndex | 6,990 ms | 11,960 ms | 4.04 rps | 4,860 MB | — | 54 ms |
  | GraphBit | 8,425 ms | — | — | — | — | 138 ms |
  | LangGraph | 10,155 ms | 16,891 ms | 2.70 rps | 5,570 MB | 39.7% | 63 ms |

  CrewAI was excluded after a 44% failure rate. The composite score weights throughput 33.3%, latency 27.8%, memory 22.2% and CPU 16.7%. — [DEV post](https://dev.to/saivishwak/benchmarking-ai-agent-frameworks-in-2026-autoagents-rust-vs-langchain-langgraph-llamaindex-338f)
- **The author's own caveats:** the LLM round-trip dominates latency, so most frameworks cluster at roughly 5.7–7.0 s. Only the outliers (LangGraph, GraphBit) show real framework overhead. The test is single tool-call only (not multi-step or multi-agent), non-streaming and model-specific. — [DEV post](https://dev.to/saivishwak/benchmarking-ai-agent-frameworks-in-2026-autoagents-rust-vs-langchain-langgraph-llamaindex-338f)
- Republications on n1n.ai extrapolate memory to 50 instances (about 51 GB vs about 279 GB). Those are projections, not measurements. — [n1n blog](https://explore.n1n.ai/blog/benchmarking-ai-agent-frameworks-performance-2026-02-19)
- **Independent counterpoint:** AIMultiple's 2,000-run study (not including AutoAgents) found LangGraph *fastest* on latency across its tasks, which contradicts the AutoAgents result that LangGraph was slowest. — [AIMultiple](https://aimultiple.com/agentic-frameworks)
- **swiftide (bosun-ai):** my searches returned no results. [unverified] From background knowledge, it is a Rust library for streaming indexing/RAG pipelines plus an "agents" module with tools, hooks and MCP support, backed by Bosun.ai, with about 600 stars as of 2025. It has no durability or budget features that I know of.
- **Other Rust crates (all [unverified] / not researched):** `adk-rs` (a Rust port of Google ADK; [docs.rs](https://docs.rs/crate/adk-rs/0.6.0/source/src/core/run_config.rs)), `claude-agent-sdk-rust` ([docs.rs](https://docs.rs/crate/claude-agent-sdk-rust/latest/source/README.md)), `rmcp` (the official Rust MCP SDK), and the Golem Rust SDK (see Q2). OpenFang markets itself as a "Rust agent OS" ([SitePoint](https://www.sitepoint.com/openfang-rust-agent-os-performance-benchmarks/)), but I did not evaluate it.

### Inferences
- Rust frameworks compete with Kedge mainly on performance and embeddability, not on Kedge's headline differentiators. AutoAgents' Wasmtime tool sandbox is the closest thing to "capability-based tool permissions" in Rust.
- For I/O-bound agents, the benchmark shows that a Rust core buys **memory (about 5x) and cold start (about 15x)**, not meaningful latency. Kedge should pitch density and embeddability, not speed.
- Rig's about 8.7k stars against LangChain/LangGraph's far larger communities suggests the Rust-agent market is niche. Kedge's bet on Python/TS embedding is the right hedge.

### Gaps
- crates.io download numbers for rig-core, autoagents and swiftide (not found).
- Funding or backing for Liquidos AI and 0xPlaygrounds (not found).
- Current swiftide feature set and star count (search returned nothing).

---

## Q2. Durable-execution platforms and their AI-agent offerings

### Takeaway
Every major durable-execution platform now ships an agent story, and they converge on one technique. LLM calls and tool calls are treated as journaled "steps" or "activities" whose results are recorded and replayed rather than re-executed. Deterministic replay of LLM agents, in the sense of "resume without re-calling the model", is therefore **commoditized**. It is delivered as a library pattern in Python and TS, with the determinism burden pushed onto the developer to varying degrees.

### Cited Findings
**Temporal**
- The OpenAI Agents SDK integration runs the agent loop (orchestration, tool selection, handoffs) inside a Workflow, and runs each model call as an Activity. Model calls retry durably and are *not* repeated during replay.
  - `activity_as_tool` turns Activities into agent tools with auto-generated schemas.
  - MCP operations run as Activities, but MCP servers themselves are outside Temporal's durability.
  - The Python integration was announced in public preview on July 30, 2025, and went **GA on March 23, 2026**. A TypeScript version exists.

  — [Temporal docs](https://docs.temporal.io/develop/python/integrations/openai-agents); [Temporal blog](https://temporal.io/blog/announcing-openai-agents-sdk-integration); [InfoQ](https://www.infoq.com/news/2025/09/temporal-aiagent); [TS docs](https://docs.temporal.io/develop/typescript/integrations/openai-agents.md)
- Temporal also has a Pydantic AI integration. — [Temporal blog](https://temporal.io/blog/build-durable-ai-agents-pydantic-ai-and-temporal)
- **Determinism burden:** Temporal's Python SDK uses a sandbox (global-state isolation plus interception of non-deterministic calls). Developers must use `workflow.now()` and `workflow.uuid4()` and keep all I/O in activities.
  - The sandbox is "not completely isolated". Third-party libraries can mutate state and break determinism.
  - Errors include `RestrictedWorkflowAccessError` and `UnintentionalPassthroughError`.
  - Escape hatches are `sandbox_unrestricted()` and `sandboxed=False`.
  - Replay tests are recommended to catch non-determinism. Code changes deployed while older executions are still running also cause non-determinism errors.

  — [Temporal Python sandbox docs](https://docs.temporal.io/develop/python/best-practices/python-sdk-sandbox); [Temporal community thread](https://community.temporal.io/t/temporal-selenium-non-deterministic-error-python-sdk/7255)
- **Funding:** a $300M Series D at a $5B valuation (Feb 2026) is reported by a secondary blog only. **[unverified]** — [startupik](https://startupik.com/durable-execution-engine-ai-agents/)
- **Licensing and pricing [unverified]:** the server is MIT-licensed. Temporal Cloud bills per "Action" plus storage. Not verified this session.

**Restate**
- Restate journals every agent step. LLM responses are stored on the Restate server and replayed during recovery via `durableCalls(ctx)` middleware for the Vercel AI SDK (`@restatedev/vercel-ai-middleware`). Tool logic runs in `ctx.run()` steps that persist and retry.
- Python has `DurableRunner` and `durable_function_tool` for the OpenAI Agents SDK (`restate.ext.openai`).
- There are also integrations for Pydantic AI and Google ADK, with the journal inspectable in the Restate UI.

— [Restate durable agents](https://docs.restate.dev/ai/patterns/durable-agents.md); [Restate ADK plugin](https://adk.dev/integrations/restate/index.md); [Pydantic article](https://pydantic.dev/articles/restate-durable-execution-pydanticai)
- **License:** source-available (BSL-style), shipped as a single binary. Restate had a seed round, amount not found. — [startupik](https://startupik.com/durable-execution-engine-ai-agents/) (secondary)

**Inngest (AgentKit)**
- `step.ai.infer()` offloads the inference request to Inngest's infrastructure while the function pauses, which saves serverless compute. `step.ai.wrap` and `step.run` journal calls. AgentKit builds networks of agents on top. — [Inngest docs](https://www.inngest.com/docs/features/inngest-functions/steps-workflows/step-ai-orchestration?ref=ai); [Inngest blog](https://www.inngest.com/blog/ai-orchestration-with-agentkit-step-ai)
- **Pricing:** billed per step execution. — [budgetforge](https://www.budgetforge.dev/tools/inngest-pricing-2026) (third-party)
- **Funding:** a Series A of about $20–21M led by Altimeter (Sep 2025). Secondary sources disagree on the amount. — [startupik](https://startupik.com/durable-execution-engine-ai-agents/)
- **License:** source-available (secondary claim). — same source

**DBOS**
- DBOS is a Postgres-backed durable-execution library, MIT-licensed. Pydantic AI's DBOS integration runs model requests, decorated tool calls and MCP communication as DBOS steps inside a DBOS workflow. — [Pydantic AI DBOS docs](https://pydantic.dev/docs/ai/integrations/durable_execution/dbos/)
- A technology partnership with Databricks was announced in April 2026, and an $8.5M raise is cited. — [startupik](https://startupik.com/durable-execution-engine-ai-agents/) (secondary, **[unverified]**)

**Golem Cloud**
- Golem is a WebAssembly-based durable agent runtime with SDKs for TypeScript, Rust (parity restored in 1.4), Scala and MoonBit. Golem 1.5 is branded "The Agent Runtime". It adds WebSocket clients and generates typed Rust crates and npm packages to call agents.
  - **License:** BUSL-1.1, transitioning to Apache 2.
  - **Cloud status:** Golem Cloud is in Developer Preview, with paid GA planned for Q3 2026. Whether that happened is not confirmed.

  — [Golem 1.5 blog](https://deploy-preview-3590--golemcloud.netlify.app/blog/golem-1-5-the-agent-runtime); [Golem 1.4 blog](https://deploy-preview-3590--golemcloud.netlify.app/blog/golem-1-4-code-first-rust-atomic-deployments-and-a-more-powerful-agent-runtime); [learn.golem.cloud](https://learn.golem.cloud/why-golem) (vendor-only sources)
- **Relevance to Kedge:** Golem gets durability transparently at the WASM host level (oplog of host-function calls) rather than via explicit step APIs. That is the closest existing analogue to "durability as a property of the runtime/language". **[unverified detail on the oplog mechanism; from background knowledge]**

**Cloudflare Workflows / Agents SDK**
- `step.do(name, cb)` persists results. Step completion is permanent and failed steps retry with backoff.
  - The docs recommend separate steps for LLM calls and tool calls, so a restart skips saved LLM responses.
  - `AgentWorkflow` gives typed access to the originating Agent (a Durable Object).
  - `ThinkWorkflow`/`step.prompt()` runs a model step inside a Workflow.
  - `startFiber()` handles in-Agent idempotent recovery.
  - Workflows went GA.

  — [Cloudflare Agents: run workflows](https://developers.cloudflare.com/agents/agent-class/run-workflows/); [Workflows GA blog](https://blog.cloudflare.com/workflows-ga-production-ready-durable-execution/); [durable agents guide](https://developers.cloudflare.com/workflows/get-started/durable-agents)

**Trigger.dev**
- Trigger.dev positions itself for "long running AI agents and workflows". Third-party sources report Pro at $50/mo, $0.25 per 10k runs and per-second compute (July 2026). — [Trigger.dev pricing](https://trigger.dev/pricing); [zenml](https://www.zenml.io/blog/trigger-dev-pricing) (third-party)
- One unverified cost benchmark priced a single agent workload at about $259/mo on Inngest Pro and about $410/mo on Trigger.dev, noting a 12.4x spread across platforms that depends on unit definitions. — [beri.net](https://www.beri.net/article/temporal-vs-inngest-vs-restate-vs-dbos-durable-execution-agent-cost)

**Vercel Workflow ("use workflow")**
- The `"use workflow"` directive makes a function durable, and `"use step"` marks units of work. The open-source Workflow SDK runs anywhere, and Vercel Workflows is the managed runtime. Workflows can sleep for minutes to months and wait for events.
- For agents, AI SDK's `WorkflowAgent` (`@ai-sdk/workflow`) replaces the deprecated `DurableAgent`. It handles tool schema serialization, step boundaries and built-in tool-approval flows. Completed results are reused on resume.

— [Vercel docs](https://vercel.com/docs/workflows); [Vercel blog](https://vercel.com/blog/a-new-programming-model-for-durable-execution); [durable agents guide](https://vercel.com/kb/guide/durable-ai-agents); [AI SDK ref](https://ai-sdk.dev/docs/reference/ai-sdk-workflow); [migration guide](https://vercel.com/kb/guide/durableagent-to-workflowagent.md)

### Inferences
- **The convergent design:** the orchestrator stays deterministic, and every LLM call and tool call is a journaled side effect. This is exactly what Kedge would do. The novelty would be *enforcement*, not the technique.
- **Vercel's directive approach is the strongest market signal for Kedge's thesis.** It is a compiler transform on JS that gives near-language-level ergonomics. "Language-ish" durability is being delivered *inside* existing languages through directives and compilers, which reduces the need for a new language.
- **Golem is the closest architectural competitor:** transparent durability at the runtime level, a Rust core, and polyglot via WASM. It is also BUSL and still pre-GA, which suggests transparent runtime durability is hard to commercialize.

### Gaps
- Exact current pricing for Temporal Cloud, Restate Cloud, DBOS Cloud and Cloudflare Workflows (not fetched).
- Primary-source funding for Temporal, Restate, DBOS and Golem (secondary or none found).
- GitHub stars and adoption metrics for each platform (not collected).

---

## Q3. Agent frameworks with checkpointing, budgets and permissions

### Takeaway
Checkpoint/resume and human-in-the-loop interrupts are standard in LangGraph, Microsoft Agent Framework, Google ADK and Pydantic AI. Budgets exist mostly as **per-run counters that end the run**: Pydantic AI `UsageLimits`, Claude Agent SDK `max_budget_usd`/`max_turns`, LangGraph `recursion_limit`, OpenAI Agents SDK `max_turns`. Budgets are rarely hierarchical, rarely preemptive mid-call, and rarely coherent across durable resume. Permissions exist as callback or allow-list gates (Claude Agent SDK `canUseTool` and permission modes), not as capability types.

### Cited Findings
**LangGraph**
- Checkpoints are saved at super-step boundaries, and you can only resume at those boundaries.
- There are three durability modes: `exit`, `async` and `sync`. The checkpointers page lists only two, which is an inconsistency in the docs.
- Time travel supports replay from a prior checkpoint and forking with modified state.
- Interrupted nodes **restart from their beginning** on resume, so code before `interrupt()` re-executes.
- `recursion_limit` caps steps.

— [durable execution](https://docs.langchain.com/oss/python/langgraph/durable-execution); [checkpointers](https://docs.langchain.com/oss/python/langgraph/checkpointers); [time travel](https://docs.langchain.com/oss/langgraph/use-time-travel); [Medium: node runs twice](https://levelup.gitconnected.com/your-langgraph-node-runs-twice-after-interrupt-thats-by-design-99ad00fc48ef)

**Pydantic AI**
- Pydantic AI supports durable execution via Temporal, DBOS, Prefect, Restate, AWS Lambda, Absurd, pgtask and Airflow. The first five are co-maintained with the vendors.
- The new API uses durability "capabilities" (`TemporalDurability`, `DBOSDurability`). `DBOSAgent` is slated for removal in v3. — [Pydantic AI durable execution](https://pydantic.dev/docs/ai/capabilities/durable_execution/overview/); [DBOS](https://pydantic.dev/docs/ai/capabilities/durable_execution/dbos/index.md)
- `UsageLimits` is a per-`run()` stop that caps tokens, requests and cost. Daily, tenant and monthly spend limits live in a separate `pydantic-ai-harness`. — [harness spend docs](https://pydantic.dev/docs/ai/harness/spend/index.md); [production guide](https://pydantic.dev/docs/ai/production/)
- I could not determine whether `UsageLimits` state survives a Temporal or DBOS resume, or whether replayed steps double-count. — (gap)
- Typed LLM calls (Pydantic `output_type`) are Pydantic AI's core value proposition. **[background knowledge; well established]**

**Claude Agent SDK**
- `max_turns` and `max_budget_usd` are both off by default. Hitting the budget ends the run with `error_max_budget_usd`. The budget accumulates across a conversation, and `/clear` resets it. — [Claude Agent SDK configuration](https://code.claude.com/docs/en/agent-sdk/configuration.md)
- A Rust community SDK describes the budget check as running *between turns*, so spend can overshoot. It is a soft cap. — [claude-agent-sdk-rust README](https://docs.rs/crate/claude-agent-sdk-rust/latest/source/README.md) (community, **[unverified for the official SDK]**)
- **Permissions:**
  - Rules are evaluated first, then the permission mode (`default`, `dontAsk`, `bypassPermissions`, etc.), then the `canUseTool` callback.
  - `bypassPermissions` overrides the callback.
  - A `sandbox` option isolates bash commands (`enabled`, `autoAllowBashIfSandboxed`, `excludedCommands`).
  - Filesystem and network limits come from permission rules (Read/Edit/WebFetch).

  — [Agent SDK permissions](https://code.claude.com/docs/en/agent-sdk/permissions); [Agent SDK permissions (docs.claude.com)](https://docs.claude.com/en/api/agent-sdk/permissions)
- Managed Agents (server-hosted agents with a managed sandbox) exist but were not researched in depth. **[unverified]**

**Microsoft Agent Framework**
- **1.0 GA on April 3, 2026** (.NET and Python). Checkpoints are saved at the end of each superstep and capture executor state, pending messages, requests/responses and shared state.
- Storage options: InMemory, File, and CosmosDB for production. Rehydration into a new instance is supported, and HITL approvals and pause/resume are available in all patterns.

— [MS devblog 1.0](https://devblogs.microsoft.com/agent-framework/?p=5212); [MS Learn checkpoints](https://learn.microsoft.com/en-us/agent-framework/workflows/checkpoints)

**Google ADK**
- `ResumabilityConfig(is_resumable=True)` on the App is available in Python ADK 1.16+. Completed tool results are returned from event history instead of re-executing.
- Tool execution is "at least once", so non-idempotent tools (payments) need protection.
- The feature was marked experimental, with modules leaving experimental in 2.14.0 per a third-party write-up. The Java class is marked deprecated.

— [ADK resume docs](https://adk.dev/runtime/resume/); [Diagrid](https://www.diagrid.io/learn/google-adk-durable-execution) (vendor); [issoh.co.jp](https://www.issoh.co.jp/md/tech/9292) (third-party); [Java ref](https://adk.dev/api-reference/java/com/google/adk/apps/ResumabilityConfig.html)

**OpenAI Agents SDK [mostly unverified this session]**
- `max_turns` limit, guardrails, built-in tracing and MCP support are from background knowledge. Durability comes via the Temporal (GA) and Restate integrations above.

**Mastra, CrewAI, Strands Agents [unverified, not researched this session]**
- **Mastra (TS):** workflows with suspend/resume and snapshots, built-in evals and OTel tracing, MCP.
- **CrewAI:** flows with state persistence. The benchmark above recorded a 44% failure rate under concurrency ([DEV](https://dev.to/saivishwak/benchmarking-ai-agent-frameworks-in-2026-autoagents-rust-vs-langchain-langgraph-llamaindex-338f)).
- **Strands Agents (AWS):** session managers (file/S3), MCP-native, OTel. Searches returned nothing on Strands.

### Inferences
- **Two incompatible meanings of "resume" coexist.** LangGraph, MAF and ADK do coarse checkpoint/restart at superstep or node granularity, where nodes re-run and side effects can duplicate. Temporal, Restate, DBOS, Inngest and Vercel do fine-grained journaling, where each call is recorded exactly once. Kedge could unify these, giving journaling semantics with zero developer ceremony. That is a real but narrow gap.
- **Budgets are the weakest-served differentiator.** Every implementation found is a counter checked between turns or requests. I found none that offers:
  - hierarchical budgets (a sub-agent inherits a slice of the parent's budget)
  - preemptive cancellation of in-flight calls
  - wall-clock deadline propagation
  - budget state that is durable and replay-consistent across resume

### Gaps
- OpenAI Agents SDK, Mastra, CrewAI and Strands features were not verified against primary docs this session.
- Claude Managed Agents permission and budget model not researched.
- Whether any framework charges replayed (cached) LLM calls against budgets.

---

## Q4. Feature matrix: which Kedge differentiators exist where; commoditized vs. unsolved

### Takeaway
Commoditized: durable resume with replay of recorded LLM/tool results, HITL interrupts, typed/structured LLM outputs, MCP tool support, and OTel tracing. Partially solved, and poorly: budgets (per-run soft caps only) and capability permissions (callback gates, Claude-Code-style rules and WASM sandboxes in AutoAgents/Golem). Largely unsolved: *automatic* parallelism of LLM/tool calls derived from data dependencies, and **unified** enforcement where budget, permissions and durability compose correctly. Unified enforcement is the most defensible Kedge gap.

### Cited Findings
Legend: Y = yes, P = partial, N = no / not found, ? = not verified. Evidence links are in Q1–Q3.

| System | Durable resume / replay | Budgets (cost/time/tokens) | Capability permissions / sandbox | Typed LLM calls | Auto-parallelism | MCP first-class | Evals / tracing |
|---|---|---|---|---|---|---|---|
| Rig | N | N | N | Y (typed extractors) ? | N | ? | P ? |
| AutoAgents | N | N | P (Wasmtime tool sandbox, opt-in) | ? | N (actors, manual) | ? | P (OTel) |
| Temporal + OpenAI Agents SDK | Y (activities, not replayed) | N (only timeouts/retries at platform level) | N | via SDK | N (manual `asyncio.gather`) | P (MCP as activities; servers not durable) | P (Temporal UI history) |
| Restate | Y (journal + `durableCalls`) | N | N | via SDK | N | ? | P (journal UI) |
| Inngest AgentKit | Y (steps) | N ? | N | ? | N ? | ? | P ? |
| DBOS | Y (steps in Postgres) | N | N | via Pydantic AI | N | Y (MCP as steps via Pydantic AI) | ? |
| Golem | Y (transparent, WASM-level) | N ? | P (WASM isolation) | Y (typed agent interfaces) | N ? | ? | ? |
| Cloudflare Workflows/Agents | Y (`step.do`) | N ? | P (isolates) | ? | N | Y ? (Agents SDK MCP) | ? |
| Vercel Workflow + AI SDK | Y (`"use step"`, `WorkflowAgent`) | N ? | P (tool approval flows) | Y (AI SDK structured output) | N | ? | ? |
| LangGraph | P (superstep checkpoints; nodes re-run) | P (`recursion_limit` only) | N | P | P (parallel branches declared by graph, not inferred) | P ? | Y (LangSmith) ? |
| Pydantic AI | Y via Temporal/DBOS/Restate/Prefect/etc. | P (`UsageLimits` per-run: tokens, requests, cost; harness for daily/tenant) | N ? | Y (core feature) | N ? | Y | Y (Logfire, pydantic-evals) ? |
| Claude Agent SDK | P (sessions resumable ?) | P (`max_budget_usd`, `max_turns`; between-turn check ?) | Y-ish (rules + modes + `canUseTool` + bash sandbox) | P | N | Y | ? |
| Microsoft Agent Framework | P (superstep checkpoints, Cosmos) | ? | ? | ? | P (graph fan-out) | ? | ? |
| Google ADK | P (resumability; at-least-once tools) | ? | ? | ? | P (ParallelAgent) ? | Y ? | P (eval tooling) ? |
| OpenAI Agents SDK | N natively (Y via Temporal/Restate) | P (`max_turns`) ? | P (guardrails) ? | Y (output_type) ? | N | Y ? | Y (tracing) ? |

Supporting facts for key cells:
- Temporal does not replay model calls on resume. — [Temporal docs](https://docs.temporal.io/develop/python/integrations/openai-agents)
- Pydantic AI `UsageLimits` caps tokens, requests and cost per run. — [Pydantic spend docs](https://pydantic.dev/docs/ai/harness/spend/index.md)
- The Claude SDK budget ends the run when hit. — [Claude docs](https://code.claude.com/docs/en/agent-sdk/configuration.md)
- AutoAgents has an opt-in Wasmtime sandbox. — [deepwiki](https://deepwiki.com/liquidos-ai/AutoAgents)
- LangGraph nodes restart on resume. — [LangGraph docs](https://docs.langchain.com/oss/python/langgraph/durable-execution)
- ADK tools run at least once. — [issoh](https://www.issoh.co.jp/md/tech/9292)

### Inferences
- **Commoditized (weak Kedge differentiators on their own):**
  - durable resume with no re-call of LLMs (at least 7 platforms)
  - typed LLM outputs (Pydantic AI, AI SDK, OpenAI SDK)
  - MCP support
  - OTel tracing
  - HITL interrupt/approve
- **Poorly solved (real opportunity):**
  - budgets that are hierarchical, preemptive, wall-clock aware and replay-consistent
  - capability-style least-privilege for tools: today it is allow-lists, callbacks or a process sandbox, never unforgeable capabilities passed to sub-agents or tools
  - cross-cutting composition: durability, budget and permissions in one coherent semantics. In today's stacks these come from three different vendors or layers.
- **Unsolved:** *automatic* parallelism inferred from data dependencies. Every system requires explicit `gather`, parallel branches, or `ParallelAgent`. (I did not search for research systems such as LLMCompiler; verify.)
- **Overall:** roughly 50–60% of Kedge's planned value list is already delivered by libraries and platforms, and delivered well for durability. Kedge's defensible wedge is the remaining 40%, plus the guarantee that everything composes. That is an argument about correctness by construction, which a language can make more credibly than a library.

### Gaps
- Many matrix cells are "?" because primary docs were not fetched for every product and feature (especially Mastra, CrewAI, Strands, Inngest budget features, and ADK/MAF budgets and permissions).
- Did not check for academic or industry systems doing automatic LLM-call parallelization (e.g., LLMCompiler, SGLang frontend). They may weaken the "unsolved" claim.

---

## Q5. Is there evidence that a language (vs. a library) is needed?

### Takeaway
There is real evidence that library-level determinism is fragile in Python and TS. Temporal's sandbox is leaky and needs escape hatches and replay tests, and LangGraph nodes re-execute. But the market is responding with *language-adjacent* techniques inside existing languages rather than new languages: Vercel's compiler directives, Golem's WASM-level transparent durability, and Pydantic AI's pluggable durability capabilities. This weakens the case for a standalone language, but supports a case for a Rust runtime with compiler-checked semantics embedded in Python and TS.

### Cited Findings
- **Temporal's own docs on the Python sandbox:**
  - It is "not completely isolated", and some libraries can internally mutate state, breaking determinism.
  - Disabling it leaves code that breaks on replay.
  - Developers must use special APIs (`workflow.now()`, `workflow.uuid4()`) and route all I/O to activities.
  - Module passthrough configuration is needed to avoid per-run reloads.

  — [Temporal Python sandbox](https://docs.temporal.io/develop/python/best-practices/python-sdk-sandbox); [Temporal KB](https://docs.temporal.io/kb/python-sandbox-environment)
- Users hit non-determinism errors from third-party libraries (Selenium) and from deploying changed code while executions are in flight. — [Temporal community](https://community.temporal.io/t/temporal-selenium-non-deterministic-error-python-sdk/7255); [Temporal community 2](https://community.temporal.io/t/unable-to-simulate-non-determinism-error/8950)
- LangGraph re-runs interrupted nodes from the start by design, so side effects before `interrupt()` duplicate. — [LangGraph durable execution](https://docs.langchain.com/oss/python/langgraph/durable-execution); [Medium](https://levelup.gitconnected.com/your-langgraph-node-runs-twice-after-interrupt-thats-by-design-99ad00fc48ef)
- Google ADK resumability gives at-least-once tool execution, so developers must make payment-type tools idempotent themselves. — [issoh.co.jp](https://www.issoh.co.jp/md/tech/9292)
- Mistral's workflow product documents its own determinism constraints, so the pain recurs across vendors. — [Mistral docs](https://docs.mistral.ai/studio/workflows/building-workflows/workflows/determinism)
- **Directive approach:** Vercel built a *new programming model* via `"use workflow"`/`"use step"` directives, a compiler transform in JS/TS. — [Vercel blog](https://vercel.com/blog/a-new-programming-model-for-durable-execution)
- **Golem:** durability comes from running agents in a WASM runtime, so user code needs no step annotations. It is still pre-GA and vendor-sourced. — [Golem why](https://learn.golem.cloud/why-golem)
- **Fragmentation of the library approach:** Pydantic AI maintains eight durable-execution backends and is already deprecating wrapper APIs (`DBOSAgent` slated for removal in v3). Vercel deprecated `DurableAgent` for `WorkflowAgent`. — [Pydantic docs](https://pydantic.dev/docs/ai/capabilities/durable_execution/dbos/index.md); [Vercel migration](https://vercel.com/kb/guide/durableagent-to-workflowagent.md)

### Inferences
- **The strongest pro-language argument:** a language can statically guarantee that workflow code is deterministic (effects typed or tracked, no ambient I/O). It can also make budgets and capabilities unforgeable values that flow through calls, and derive parallelism from dataflow. Libraries in Python and TS can only approximate these with sandboxes, conventions and runtime checks, and the evidence above shows those approximations leak.
- **The strongest counter-argument:** the industry has largely solved the *practical* problem with "steps" or "activities". Most agent code is just "call LLM, call tool" loops where journaling every call is sufficient and determinism pain is modest. The pain concentrates in complex orchestration logic and in versioning in-flight runs, which Kedge would also have to solve.
- **Positioning implication:** Kedge's best framing is probably not "a durable agent language" (commoditized) but "a runtime where durability, budgets, capabilities and parallelism are compositional, checked guarantees". Kedge would plug into existing durable backends (Temporal, Restate, DBOS) rather than compete with them, mirroring Pydantic AI's pluggable approach.
- **Adoption risk:** new languages face steep adoption barriers, and comparable "durable-by-construction" efforts (Golem, which pivoted to agents and is BUSL and pre-GA) have not achieved mainstream traction per available evidence.

### Gaps
- I found no HN threads or user surveys quantifying developer pain with Temporal determinism in Python and TS (only docs and forum anecdotes). An HN or Reddit search would strengthen this.
- Workflow-versioning pain (patching or versioning in-flight runs) was not researched, but it is likely central to the language-vs-library argument.
- No data on whether existing DSL-style agent languages (BAML, DSPy signatures, etc.) have gained adoption. Other researchers may cover this.
