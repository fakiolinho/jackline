# Competitor Agent Programming Languages (landscape for "Kedge")

Research date: 2 December 2026. All star counts / versions are as captured from the cited page on that date unless otherwise stated. "Unverified" = self-reported by project or from an aggregator only. Feature ratings use: Y = yes, P = partial, N = not mentioned / no (absence on README is not proof of absence).

Kedge planned differentiators abbreviated as: DUR (durable/resumable runs), REP (deterministic replay), BUD (runtime-enforced cost/time/token budgets), CAP (capability-based tool permissions), TLLM (typed LLM calls), PAR (automatic parallelism of LLM/tool calls), MCP (MCP tools first-class), EVT (built-in evals/tracing), EMB (embeddable in Python/TS).

## Which projects already offer durable execution/replay, budgets, capability permissions, auto-parallelism? Which is closest to Kedge's planned scope?

### Takeaway
No project matches Kedge entirely, but **Nudge** (NekomyaDev, Rust compiler, compiles to Python & TS, typed `llm` blocks, declared effects, compile-time and runtime budgets, trace replay, `par map`/`race`, MCP, evals, checkpoint/resume) covers almost every planned differentiator on paper and is the single closest competitor, though tiny (20 stars). **Chidori** (Rust core, durable/replayable/resumable TS agents, deny-by-default sandbox, OTLP) is the closest on the durable-execution and replay axis but is a runtime for plain TypeScript, not a language. **Tactus** (Lua DSL on PyPI) has checkpoint/resume, sandboxing, MCP, BDD tests and evals. **Harn** (Rust) has replay, tool permissions, MCP, and evals. True *automatic* parallelism (inferred by compiler/runtime rather than explicit `spawn`/`par`) appears only in the academic Jac "Agent-Native" work.

### Cited Findings

**Feature matrix (from cited project pages, Dec 2026)**

| Project | DUR | REP | BUD | CAP | TLLM | PAR | MCP | EVT | EMB Py/TS |
|---|---|---|---|---|---|---|---|---|---|
| Nudge | Y | Y | Y (compile-time estimate + runtime ceiling) | P (effect system, 14 effects) | Y | P (explicit `par map`/`race`/`all`) | Y | Y | Y (compiles to Py & TS) |
| Chidori (not a language) | Y | Y (byte-identical) | N | Y (deny-by-default sandbox, approval gates) | N | P (fan-out, actors, forking) | N | Y (OTLP, golden evals) | P (HTTP-client SDKs only) |
| Tactus | Y | P (replay-based recovery) | P (tracking; limits only in evals) | Y (restricted Lua VM) | P (typed procedure I/O) | P (async spawn/wait) | Y | Y (BDD + evals) | Y (Python package) |
| Harn | Y (saved state/sessions) | Y | P (`max_iterations`; cost shown, not enforced) | Y | P (typed tools) | N | Y (+ACP, A2A) | Y | N (CLI/protocols) |
| Symbiont | N | N | N | Y (Cedar policies, sandboxes) | N | N | Y (SchemaPin) | Y (signed audit, OTLP) | P (HTTP SDKs) |
| Weft (WeaveMindAI) | Y (Restate) | N | N | N | P (end-to-end typing) | N | N | N | N |
| Haira | N | N | N | N | P (typed struct output) | P (`spawn {}`) | Y (client+server) | Y (eval blocks, Langfuse) | N (Go binary) |
| AgentLang (Fractl) | N | N | N | P (RBAC) | P | N | Y (serve as MCP) | N | P (TS/Node) |
| Salesforce Agent Script | N | N | N | N | P (typed vars) | N | N | N | N (Salesforce-only runtime) |
| Vercel Zero | N | N | N | Y (compile-time World capability) | N | N | N | N | N |
| Mog | N | N | P (host time limits) | Y (host-supplied functions only) | N | N | N | N | Y (C ABI host lib, tested with Bun) |
| Jac (Agent-Native paper) | N | N | N | N | Y (`by llm()`) | Y (speculative execution via config/program analysis) | ? | ? | Y (Python superset) |

**Nudge — closest scope match**
- Self-description: "typed, replayable, budget-aware programming language for LLM agents — compiles to Python & TypeScript" — [GitHub NekomyaDev/nudge](https://github.com/NekomyaDev/nudge)
- Compiler `nudgec` (check/run/build/test); native bytecode VM is the default engine; can package standalone binaries; WASM target for offline replay — [GitHub](https://github.com/NekomyaDev/nudge)
- Compiler written in Rust "(zero dependencies)" — [DEV launch post](https://dev.to/nekomyadev/i-got-tired-of-parsing-llm-output-by-hand-so-i-wrote-a-programming-language-for-agents-1a9g)
- Syntax: functions declare effects (`uses LLM`); `llm"""..."""` blocks with typed output `schema`, `model`, `budget`, `retry`; schema violations trigger repair retries — [GitHub](https://github.com/NekomyaDev/nudge)
- 14 declared effects (LLM, Tool, IO, Workspace, Store, Process...); undeclared use is a compile error; functions without `uses` are proven pure — [GitHub](https://github.com/NekomyaDev/nudge)
- Budgets: `nudgec cost` static worst-case token estimate per function; `NUDGE_BUDGET` run-wide runtime ceiling with reservation release on cancel — [GitHub](https://github.com/NekomyaDev/nudge)
- Replay: every run writes an open "NTF v1" JSONL trace; replays at $0; traces diffable in CI; resume from trace prefix (`NUDGE_RESUME`); persistent typed KV store — [GitHub](https://github.com/NekomyaDev/nudge)
- Parallelism: `par map`, `race`, `all` with cooperative cancellation; spawn/join/cancel — [GitHub](https://github.com/NekomyaDev/nudge)
- MCP via `NUDGE_MCP_SERVERS` (stdio); commands `eval`, `compare`, `explain`, `trace-diff`, `trace-view`, `audit`, `fuzz`; traces redacted by default — [GitHub](https://github.com/NekomyaDev/nudge)
- Adoption: 20 stars, 12 forks, 692 commits; README badge v1.4.0; no release dates shown — [GitHub](https://github.com/NekomyaDev/nudge)
- License conflict: launch post says MIT and "v1.0 just shipped"; repo page says Apache-2.0 — [DEV](https://dev.to/nekomyadev/i-got-tired-of-parsing-llm-output-by-hand-so-i-wrote-a-programming-language-for-agents-1a9g); [GitHub](https://github.com/NekomyaDev/nudge)

**Chidori (ThousandBirdsInc) — closest on durability; not a language**
- "every run is durable, replayable, and resumable by default"; each LLM/tool/HTTP side effect recorded as a host call — [README](https://raw.githubusercontent.com/ThousandBirdsInc/chidori/main/README.md)
- Explicitly "plain TypeScript — not a graph or a DSL"; single Rust binary with embedded pure-Rust JS engine (no Node/Deno/V8) — [README](https://raw.githubusercontent.com/ThousandBirdsInc/chidori/main/README.md)
- Replay makes zero LLM calls, byte-identical output; resume in new process after crash; `--until-seq` time travel; storage on S3/SQLite/Durable Objects — [README](https://raw.githubusercontent.com/ThousandBirdsInc/chidori/main/README.md)
- Deny-by-default sandbox; approval before tool calls/network/workspace writes; `--trusted` fails closed — [README](https://raw.githubusercontent.com/ThousandBirdsInc/chidori/main/README.md)
- Fan-out, run forking into sub-runs, actors with mailboxes/supervision trees; OTLP spans per host call with `gen_ai.*` token attributes; checkpoint-backed golden eval cases — [README](https://raw.githubusercontent.com/ThousandBirdsInc/chidori/main/README.md)
- No budgets, no MCP mentioned; npm/PyPI SDKs are HTTP clients, no native bindings; Apache-2.0; no version number shown — [README](https://raw.githubusercontent.com/ThousandBirdsInc/chidori/main/README.md)

**Tactus (AnthusAI)**
- Lua-based DSL for tool-using agent workflows, "bounded autonomy"; `pip install tactus`; Python 3.10–3.13 — [PyPI](https://pypi.org/project/tactus/)
- Every agent turn, tool call and human interaction checkpointed; suspend/resume; `Step.checkpoint` wraps non-deterministic ops so replay returns saved results — [PyPI](https://pypi.org/project/tactus/); [GitHub](https://github.com/AnthusAI/Tactus)
- Restricted Lua VM: no filesystem/network/env access by default; only supplied tools available — [PyPI](https://pypi.org/project/tactus/)
- Cost/token/latency tracking; `max_cost_per_run`/`max_tokens_per_run` thresholds apply only to `tactus eval`, not production enforcement — [GitHub](https://github.com/AnthusAI/Tactus)
- Typed procedure inputs/outputs; async procedures spawn/wait with timeouts; MCP tools via `mcp` namespace; Gherkin BDD (`tactus test`) and LLM-judge evals (`tactus eval`); HITL primitives (approve/input/review) — [PyPI](https://pypi.org/project/tactus/)
- Version 0.53.4 released 22 Oct 2026; MIT; sole maintainer Anthus (anthus.ai) — [PyPI](https://pypi.org/project/tactus/)
- Repo: 4 stars, 0 forks, 1,055 commits — [GitHub](https://github.com/AnthusAI/Tactus)
- Books exist: "Learning Tactus" and "Programming Tactus" — [Learning Tactus](https://anthusai.github.io/Learning-Tactus/chapters/01-what-is-tactus.html); [Programming Tactus PDF](https://anthusai.github.io/Programming-Tactus/pdf/Programming-Tactus.pdf)

**Harn (burin-labs)**
- Programming language and runtime for AI agents; written in Rust; pre-1.0; Apache-2.0 OR MIT; CLI installs `harn`, `harn-dap`, `harn-lsp` — [GitHub](https://github.com/burin-labs/harn)
- Syntax: `fn main(harness: Harness)`, typed `tool` declarations, `import { ... } from "std/..."` — [GitHub](https://github.com/burin-labs/harn)
- Saved execution state, run history, sessions across calls; replay of recorded execution and model responses; tool permissions, execution limits (`max_iterations`), sandbox boundary; MCP/ACP/A2A; evals and "receipts", local portal timeline with token use and cost — [GitHub](https://github.com/burin-labs/harn)
- Listed in Zed as a native ACP coding agent running `.harn` pipelines — [zed.dev](https://zed.dev/acp/agent/harn)
- Crates on docs.rs: harn-cli 0.8.x, harn-stdlib up to 0.8.93, harn-vm crate exists (bytecode VM implied) — [docs.rs harn-stdlib](https://docs.rs/crate/harn-stdlib/0.8.93/source/src/stdlib/); [docs.rs harn-vm](https://docs.rs/crate/harn-vm/0.7.53/source/src/)
- 34 stars, 6 forks, 7,976 commits on main (very high activity for a small project) — [GitHub](https://github.com/burin-labs/harn)
- Used by Burin Code coding workbench; docs at harnlang.com — [search summary of repo/wiki](https://github.com/burin-labs/harn/wiki)

**Symbiont / `symbi` (ThirdKey)**
- Rust-native runtime for running agents under policy, identity and audit; reference implementation of "Open Agent Trust Stack (OATS)" — [GitHub ThirdKeyAI/Symbiont](https://github.com/ThirdKeyAI/Symbiont)
- `.symbi` DSL (legacy `.dsl`) with `metadata`, `agent`, `policy` (allow/deny/require/audit), `with` (memory, privacy, sandbox), `schedule`, `webhook`, `channel` blocks — [GitHub](https://github.com/ThirdKeyAI/Symbiont); [DSL guide](https://docs.rs/crate/symbi/1.8.0/source/docs/dsl-guide.md)
- Observe-Reason-Gate-Act loop with typestate-enforced phases; Cedar authorization; Docker/gVisor/Firecracker sandboxes; SchemaPin MCP schema verification; ToolClad argument contracts; AgentPin ES256 identity; hash-chained Ed25519-signed audit journals; OTLP — [GitHub](https://github.com/ThirdKeyAI/Symbiont)
- Python and JS/TS SDKs are HTTP clients; Rust recommended for production — [GitHub](https://github.com/ThirdKeyAI/Symbiont)
- Crate versions 0.1.0 → 1.14.2 (latest seen) — [docs.rs](https://docs.rs/crate/symbi/1.14.2/source/README.md)
- 58 stars, 11 forks; Community Edition Apache-2.0 (one docs.rs snippet says MIT — conflict), Enterprise commercial — [GitHub](https://github.com/ThirdKeyAI/Symbiont); [docs.rs search snippet](https://docs.rs/crate/symbi/0.1.0)

**Weft**
- Note: `github.com/Strattoon/weft` returned HTTP 404 on 2 Dec 2026; a search snippet described it as "a programming language for AI systems" where "LLMs, humans, APIs, and infrastructure are base ingredients", with stable "language, type system, and durable executor" — [search result for Strattoon/weft](https://github.com/Strattoon/weft) (unverified; page unreachable)
- This text matches WeaveMindAI/weft, open-sourced April 2026 by Quentin Feuillade–Montixi: Rust compiler/type system/executor, node-and-edge syntax with typed nodes, visual graph view, Restate for durable execution (multi-day human approval uses same code), OpenRouter LLM nodes, optional Kubernetes — [Luca Berton blog, 18 Apr 2026](https://lucaberton.com/blog/weft-programming-language-ai-agents-durable-execution/)
- WeaveMind README: main branch inactive while being rebuilt in `mvp` branch, planned release August 2026 — [GitHub WeaveMindAI/weft](https://github.com/WeaveMindAI/weft)

**Haira (mrzdevcore)**
- "The programming language for AI agents"; providers, tools, agents, workflows are keywords; transpiles to Go (Lexer→Parser→Checker→Go codegen→`go build` single binary); `haira emit` shows Go — [GitHub](https://github.com/mrzdevcore/haira)
- Features: SSE/WebSocket streaming, agent handoffs, parallel `spawn { }`, `conversation(max_turns: N)` memory, generative UI, `@retry`, MCP client+server, eval blocks, Langfuse observability, `--target claude-code` export, typed struct output — [GitHub](https://github.com/mrzdevcore/haira)
- 6 stars, 1 fork, 157 commits; Apache-2.0; created ~late Nov 2025; no releases; "not yet production-ready" — [GitHub](https://github.com/mrzdevcore/haira); [ecosyste.ms](https://awesome.ecosyste.ms/projects/github.com%2Fmrzdevcore%2Fhaira)

**AgentLang (agentlang-ai / Fractl)**
- Current repo: "declarative DSL (built on TypeScript) for creating AI Agents and full-stack Agentic Apps"; constructs `agent`, `flow`, `decision`, `directive`, `scenario`, `entity`, `relationship`, `event`; Node 20+ (and Deno, browser); `@rbac` annotations; `@public` events exposed as MCP tools — [GitHub](https://github.com/agentlang-ai/agentlang)
- Earlier 0.6.x releases were Clojure-based ("open-source programming language and framework") — [cljdoc](https://cljdoc.org/d/com.github.agentlang-ai/agentlang/0.6.2)
- `agentlang2` npm package exists (v0.0.2 README on jsDelivr) — [jsDelivr](https://cdn.jsdelivr.net/npm/agentlang2@0.0.2/README.md); npm `agentlang` at 0.10.4 per aggregator — [packages.ecosyste.ms](https://packages.ecosyste.ms/registries/npmjs.org/packages/agentlang)
- 59 stars, 2 forks; license "Sustainable Use v1.0" (source-available, not OSI); links to Fractl (fractl.io) — [GitHub](https://github.com/agentlang-ai/agentlang)

**Salesforce Agent Script**
- Language for Agentforce agents; logic instructions (`->`) deterministic, prompt instructions (`|`) go to LLM; compiled to lower-level metadata for the reasoning engine — [Salesforce dev docs](https://developer.salesforce.com/docs/ai/agentforce/guide/ascript-lang.html)
- Single-file, indentation-sensitive, YAML/Python-like; canvas + script views; VS Code Agentforce DX extension — [Salesforce blog](https://www.salesforce.com/blog/?p=142129); [Get started](https://developer.salesforce.com/docs/ai/agentforce/guide/agent-script.html)
- Included with Agentforce at no extra charge — [Salesforce](https://www.salesforce.com/agentforce/script/)
- Open-sourced April 2026: parser, linter, compiler, LSP, VS Code/Monaco, playground, formal spec (TypeScript; tree-sitter C/WASM). Runtime NOT open-sourced; compiled output runs only on Salesforce — [GitHub salesforce/agentscript](https://github.com/salesforce/agentscript)
- 279 stars, 54 forks, 65 commits; Apache-2.0 — [GitHub](https://github.com/salesforce/agentscript)

**Vercel Zero (vercel-labs/zero, also "zerolang")**
- Experimental systems language (C/Rust space) whose compiler targets AI agents as primary users; introduced by Chris Tate 15 May 2026; Apache-2.0; v0.3.4 and >5,200 stars as of InfoQ Aug 2026 — [InfoQ](https://www.infoq.com/news/2026/08/vercel-ships-zero-ai)
- All subcommands support `--json`; stable diagnostic codes with typed repair metadata; `zero fix --plan --json`; functions touching the outside world must accept a compiler-enforced `World` capability; v0.3.0 graph-first authoring (`zero.graph` is compiler input, `.0` files are projections; `zero query`/`zero patch` with hash-checked edits) — [InfoQ](https://www.infoq.com/news/2026/08/vercel-ships-zero-ai)
- Pre-1.0; README warns against production/sensitive data — [MarkTechPost](https://www.marktechpost.com/2026/05/17/vercel-labs-introduces-zero-a-systems-programming-language-designed-so-ai-agents-can-read-repair-and-ship-native-programs/)
- HN criticism: little beyond capabilities; structured errors are old; agents perform best in languages well represented in training data — [InfoQ](https://www.infoq.com/news/2026/08/vercel-ships-zero-ai)
- Note: Zero is a language *for coding agents to write*, not for *building/running* agents — not a direct Kedge competitor.

**Mog (Show HN)**
- "Statically typed Lua" for agents to write/load/run as plugins/hooks; ~3,200-token spec; no operator precedence, no implicit coercion, no macros; AOT native via Rust port of QBE, compiler runs in-process; host-supplied functions only (no syscalls/libc); host time limits via cooperative interrupt polling (~10% overhead); C ABI host lib tested with Bun — [HN thread mirror](https://hn.svelte.dev/item/47312728)
- 163 points; criticisms: Deno+TS already sandboxes; no training data; no LSP/stdlib/module system — [HN mirror](https://hn.svelte.dev/item/47312728)

**Jac (Agent-Native by Design, arXiv 2611.21298)**
- Python-superset with `by llm()` typed model operations, Object-Spatial Programming for workflow/state, `visit ... by llm()` model-guided routing; compiler/runtime use the explicit link for dependency analysis and automatic optimization; speculative execution and service partitioning "through configuration alone" — [arXiv 2611.21298](https://arxiv.org/abs/2611.21298)

**Lesser projects**
- APL (stancsz/AgentProgrammingLanguage): statically-typed DSL that compiles/transpiles to Python; goals include formal grammar, "static capability typing", deterministic semantics — [search snippet of GitHub README](https://github.com/stancsz/AgentProgrammingLanguage). Repo page returned HTTP 404 on 2 Dec 2026 (deleted/renamed/private?).
- `agentscript` (PyPI): "isomorphic programming language for AI agents" with Python server-side interpreter and browser renderer; tag syntax for tool calls; 0.1.0 was a Rust interpreter; `agentscript_pyo3` bindings; depscope shows v0.1.3 with health 30/100 — [PyPI](https://pypi.org/project/agentscript); [agentscript-pyo3](https://pypi.org/project/agentscript-pyo3); [depscope](https://depscope.dev/pkg/pypi/agentscript)
- "plumbing" (William Waites, guest post on John Baez's n-Category Café, 11 Mar 2026): statically typed language for coordinating LLM agents using category theory; `!A` = stream of As; has compiler and runtime ("working code") — [search summary of golem post](https://golem.ph.utexas.edu/category/2026/03/a_typed_language_for_agent_coordination.html). Direct fetch timed out; details unverified.

### Inferences
- Nudge is effectively a feature-level pre-emption of Kedge's pitch ("typed, replayable, budget-aware... compiles to Python & TypeScript", Rust compiler). Kedge must differentiate on something Nudge lacks: true in-process embedding (Rust core as a native Python/TS extension rather than transpilation), *automatic* (inferred) parallelism vs Nudge's explicit `par`, capability-based (object-capability) permissions vs effect declarations, durable execution with a real workflow-engine backend, and adoption/ecosystem.
- Chidori proves demand for "durable TS on a Rust core" but deliberately avoids a new language — the strongest counter-argument to Kedge's language bet ("why not just record/replay plain TS?").
- Capability security is now table stakes in this niche (Zero, Mog, Symbiont, Chidori, Tactus all have it in some form).
- Runtime-enforced budgets are rare: only Nudge has a real runtime ceiling; Tactus/Harn only track costs. This remains a credible differentiator if Kedge does it per-call with time+cost+tokens.

### Gaps
- Strattoon/weft and stancsz/AgentProgrammingLanguage returned 404 on 2 Dec 2026; their current status could not be verified.
- Chidori star count and version not captured; Vercel Zero star count after Aug 2026 not verified.
- golem.ph.utexas.edu post could not be fetched (timeout); "plumbing" implementation language and repo unverified.
- No independent benchmarks exist for any of these languages' speed claims; only Zero's binary size (16.2 KiB hello-world) and Mog's ~10% interrupt-poll overhead are stated.
- Funding: no funding information found for Anthus, burin-labs, ThirdKey, NekomyaDev, ThousandBirds, WeaveMind, or Fractl in this pass.
- A search result listed `github.com/nlj3/kedge` (returned 404) — possible name collision with "Kedge"; could not confirm what it is.

## Which are gaining traction vs. abandoned?

### Takeaway
Only corporate-backed projects have meaningful traction: Vercel Zero (>5,200 stars by Aug 2026, but not an agent-runtime language) and Salesforce Agent Script (279 stars, but its runtime is proprietary and its users are Agentforce customers). Every independent agent language sits at 4–60 stars despite heavy commit activity (Harn ~8k commits, Tactus ~1k, Nudge ~700) — active but untested by adoption. Several (APL, Strattoon/weft, WeaveMind main branch) appear abandoned, deleted or in rewrite.

### Cited Findings
- Vercel Zero: v0.3.4, >5,200 stars, Apache-2.0 (Aug 2026) — [InfoQ](https://www.infoq.com/news/2026/08/vercel-ships-zero-ai)
- Salesforce Agent Script: 279 stars, 54 forks, 65 commits — [GitHub](https://github.com/salesforce/agentscript)
- Symbiont 58 stars; crate up to 1.14.2 — [GitHub](https://github.com/ThirdKeyAI/Symbiont); [docs.rs](https://docs.rs/crate/symbi/1.14.2/source/README.md)
- AgentLang 59 stars — [GitHub](https://github.com/agentlang-ai/agentlang)
- Harn 34 stars, 7,976 commits; frequent crate releases (harn-stdlib 0.8.93) — [GitHub](https://github.com/burin-labs/harn); [docs.rs](https://docs.rs/crate/harn-stdlib/0.8.93/source/src/stdlib/)
- Nudge 20 stars, 692 commits, v1.4.0 — [GitHub](https://github.com/NekomyaDev/nudge)
- Tactus 4 stars, 1,055 commits, v0.53.4 on 22 Oct 2026 (active release cadence) — [GitHub](https://github.com/AnthusAI/Tactus); [PyPI](https://pypi.org/project/tactus/)
- Haira 6 stars, 157 commits, no releases — [GitHub](https://github.com/mrzdevcore/haira)
- Mog Show HN: 163 points — [HN mirror](https://hn.svelte.dev/item/47312728)
- WeaveMind Weft main branch inactive, rebuild planned for Aug 2026 — [GitHub](https://github.com/WeaveMindAI/weft)
- agentscript (PyPI) health score 30/100 — [depscope](https://depscope.dev/pkg/pypi/agentscript)
- Other 2026 entrants found: ilo (open-sourced Feb 2026, pre-1.0, crate ilo 26.5.0) — [docs.rs](https://docs.rs/crate/ilo/latest); KARN (token-efficient) — [DEV](https://dev.to/gautamkishore/karn-language-agents-speak-2a0h); nanolang (Jordan Hubbard, Jan 2026, LLM-friendly, mandatory tests) — [Simon Willison](https://simonwillison.net/2026/jan/19/nanolang); Neander — [DEV](https://dev.to/newadventuresinit/neander-an-agent-first-programming-language-3i3o); lashlang (Rust crate, alpha) — [docs.rs](https://docs.rs/crate/lashlang/0.1.0-alpha.45); Turn (compiled actor-based language, arXiv 2603.08755) — [arXiv](https://arxiv.org/html/2603.08755v1); λA typed lambda calculus for agent composition (arXiv 2604.11767) — [arXiv](https://arxiv.org/html/2604.11767); MSC-based coordination DSL (arXiv 2604.17612) — [arXiv](https://arxiv.org/abs/2604.17612); Mark Marron-adjacent "malang" blog post on designing a language in the age of agents (13 Mar 2026) — [Yoric](https://yoric.github.io/post/designing-a-language-in-the-age-of-agents)

### Inferences
- The category is crowded with solo/small-team projects but has no breakout independent winner; distribution (Salesforce, Vercel) dominates star counts. Kedge's go-to-market risk is the same as every competitor's: a great feature list does not translate to adoption without a distribution channel or embeddability into existing Python/TS codebases.
- The HN objection "agents perform best in languages with training data" recurs ([InfoQ](https://www.infoq.com/news/2026/08/vercel-ships-zero-ai); [Mog HN](https://hn.svelte.dev/item/47312728)); Kedge should plan for a compact spec (Mog's ~3,200 tokens) that fits in an agent's context.

### Gaps
- No download stats captured (pypistats for tactus exists but numbers not retrieved — [PyPI Stats](https://pypistats.org/packages/tactus)).
- Commit recency (last commit date) not available for most repos from fetched pages.

## What ideas from the academic papers/essays should Kedge adopt, and what do they say the open problems are?

### Takeaway
The papers converge on: make LLM calls, workflow state, and routing visible to the compiler so it can optimize and analyze them (Jac); specify agent behavior over *traces and state*, check before deploy, monitor at runtime, repair from failures (Barke & Murali); co-design agent, language/tools and runtime (Marron). Ronacher adds agent-ergonomic language design: explicit effects, typed results not exceptions, greppable/local code, single pass/fail signal, deterministic mockable tests. Open problems: composable typed errors, behavior preservation under optimization, quality parity, and adoption cost of new languages.

### Cited Findings
- **Agent-Native by Design** (Dantanarayana, Kashmira, Ma, Prabhashana, Tang, Mars; submitted 16 Nov 2026): agentic apps glue LLM calls, workflow logic, state, model routing; splitting logic between app code and framework hides control flow/state dependencies from the compiler. Proposes Agent-Native Programming in Jac: `by llm()`, Object-Spatial Programming, `visit ... by llm()`. Reports 1.8–8.7x less AI-integration code vs OpenAI SDK across 5 benchmarks with "competitive" quality; speculative execution and service partitioning enabled by config, preserving behavior "under stated conditions" — [arXiv 2611.21298](https://arxiv.org/abs/2611.21298)
- **Agents as Software** (Shraddha Barke, Adithya Murali; 26 Sep 2026; Onward! at SPLASH 2026): agent "program" is spread across prompts, tools, memories, workflows, traces so ordinary testing is insufficient; agenda: specify behavior over traces and state, check before deployment, monitor during execution, improve from observed failures; goal is structure to be "reasoned about, controlled, and repaired", not determinism — [arXiv 2609.32198](https://arxiv.org/abs/2609.32198)
- **Toward an Agentic Infused Software Ecosystem** (Mark Marron; 24 Feb 2026): three pillars — agents, languages/APIs/tools (also a human–agent communication medium), runtime where agents act — must advance holistically; names no specific languages in abstract — [arXiv 2602.20979](https://arxiv.org/abs/2602.20979)
- **Ronacher, "A Language For Agents"** (9 Feb 2026): cheaper code makes new languages *more* viable; want: no-LSP-needed readability, explicit side effects propagated by tooling, typed results over exceptions, diff-stable syntax, greppable symbols, local reasoning, no import cycles/cacheable tests, deterministic mockable tests, single lint+compile+test command with auto-fixes. Criticizes heavy inference, significant whitespace, macros, re-exports, exceptions, flaky tests. Open problems: whether RL can teach exception handling, composable typed results, implicit-context propagation, braces vs whitespace token efficiency, generics/comptime vs macros, using agent performance as a measurable design signal — [lucumr.pocoo.org](https://lucumr.pocoo.org/2026/2/9/a-language-for-agents/)
- **plumbing** (Waites, Mar 2026): statically typed stream types (`!A`) for agent coordination with formal checks; follow-up "The Agent That Doesn't Know Itself" (20 Mar 2026) — [golem.ph.utexas.edu](https://golem.ph.utexas.edu/category/2026/03/a_typed_language_for_agent_coordination.html) (search summary only)

### Inferences
- Adopt from Jac: make LLM calls and tool calls first-class IR nodes so the compiler can build a dependency graph — this is the mechanism that makes Kedge's "automatic parallelism" credible (and enables speculative execution).
- Adopt from Barke & Murali: trace-level specifications (temporal properties over tool-call traces) as part of built-in evals, plus runtime monitors — fits Kedge's tracing + capability model.
- Adopt from Ronacher/Zero: explicit effects/capabilities in signatures, typed results, JSON diagnostics with stable codes and machine-applicable fixes, one `kedge check` pass/fail command, compact spec for agents to write Kedge itself.
- Marron (author of Bosque, per general knowledge — not verified in this pass) frames the runtime as a co-equal pillar, supporting Kedge's emphasis on a durable/budgeted runtime rather than syntax alone.

### Gaps
- Full texts of 2609.32198 and 2602.20979 were not read; only abstracts. Specific language constructs and explicit "open problems" sections were not captured.
- Jac's own adoption/maturity (jaseci) was not profiled in this pass.
