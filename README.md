# Jackline

[![Main](https://github.com/fakiolinho/jackline/actions/workflows/main.yml/badge.svg)](https://github.com/fakiolinho/jackline/actions/workflows/main.yml)
[![Docs](https://img.shields.io/badge/docs-fakiolinho.github.io%2Fjackline-blue)](https://fakiolinho.github.io/jackline/)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)

A safety line for AI agents. A jackline is the line along a ship's deck that crew clip into, so they can move anywhere without going overboard. Jackline does the same for agents: an embeddable Rust kernel, used from Python and TypeScript, that sits between an agent and the outside world.

Every LLM call, tool call, approval and sub-agent that goes through Jackline is:

- **budgeted:** worst-case cost is reserved before each call, so a run can never overspend;
- **permission-checked:** tools can only be used through permissions the agent was given, and permissions can only be narrowed;
- **policy-checked on data flow:** untrusted or secret data can't reach the tools the policy forbids;
- **journaled:** recorded before and after it runs, so runs can be resumed safely, audited and replayed as tests.

> **Status: pre-1.0, not yet ready for production.** The library works end to end from Python and TypeScript (Node.js 20+, newer and less tried): recording, offline replay, hard budgets, capabilities, data-flow policy, human approvals, crash-safe resume, tool-using agent loops and a CLI. A [gateway](https://fakiolinho.github.io/jackline/guides/gateway/) brings budgets, tool policy, a privacy-aware journal and replay to agents in any language; since 0.2.0 it also enforces time limits and shows agents the budget they have left, and refuses calls in a form agents can act on; since 0.3.0 it reads the commands in shell tool calls and keeps a run's labels when the history is edited; since 0.4.0 an egress proxy checks and records an agent's own connections; since 0.5.0 it routes Gemini, gives each agent a key that stands for its scope, and shares a run's labels across gateways. The gateway now writes the shared kernel journal format, shares budgets in Redis or PostgreSQL, and migrates old `jackline-gateway-2` journals. Python and TypeScript include a best-effort `strict` mode that refuses direct socket, UDP and subprocess calls outside mediated effects. Journal format version `1` and the public API surface are frozen for 1.0 with compatibility tests. On 2026-12-20 the Real APIs workflow ran 22/22 framework runs through the gateway against real OpenAI and Anthropic models (JSON and streaming), refused every refund and verified the journal. On [AgentDojo](benchmarks/agentdojo/README.md), a fully hijacked scripted model got none of 935 action-based attacks through. With Claude Haiku 5.5, strict labels completed 35% of legitimate tasks against 90% undefended, which is the known cost of strict labels. What's left before production use is in the [road to production](docs/production-readiness.md).

**Documentation: https://fakiolinho.github.io/jackline/**: [quickstart](https://fakiolinho.github.io/jackline/getting-started/quickstart/), [concepts](https://fakiolinho.github.io/jackline/concepts/overview/), [guides](https://fakiolinho.github.io/jackline/guides/anthropic/), [API reference](https://fakiolinho.github.io/jackline/reference/python-api/) and the [security model](https://fakiolinho.github.io/jackline/security-model/).

## Install

```bash
pip install jackline
```

Jackline is on [PyPI](https://pypi.org/project/jackline/). Releases are also on [GitHub Releases](https://github.com/fakiolinho/jackline/releases), with a CLI container at `ghcr.io/fakiolinho/jackline`.

For TypeScript, from npmjs.org (pre-releases are under the `next` tag):

```bash
npm install jackline@next
```

Tests run on macOS, Linux and Windows; the Windows npm package isn't published yet. See [Jackline for TypeScript](https://fakiolinho.github.io/jackline/typescript/).

## What works today

### Recording and replay (M1)

- **Every effect is journaled before it runs.** LLM calls, tool calls, clock reads and random numbers go through the Rust kernel. Each intent is written durably to a hash-chained SQLite journal before the call is allowed.
- **Any recorded run replays offline** with zero model or tool calls, and returns the same result.
- **Changes are caught.** If the agent's code makes a different call, skips one or returns something else, replay raises `Divergence` naming the exact call and showing both versions.
- **Parallel calls replay correctly** in any completion order (`run.gather`).
- **Edited journals are detected** through the hash chain, and each run's head is recorded (and can be signed with `JACKLINE_JOURNAL_KEY`) to catch truncation. Journal format version `1` is checked on open.
- **An Anthropic adapter** uses your own `anthropic` client, with server-side refusal fallbacks on by default.

```python
import jackline as jl


@jl.tool(effect="read_only")
async def lookup_order(order_id: str) -> dict: ...


async def agent(run: jl.Run, order_id: str):
    order = await run.call(lookup_order, order_id=order_id)
    reply = await run.llm(model, [jl.user(order)])
    return run.reveal(reply.text)


result = await jl.start(agent, "1042", run_id="t-77", journal="runs.db")
again = await jl.replay(agent, "t-77", journal="runs.db")  # no network, same result
```

### Hard budgets (M2)

- **A run can never overspend.** Before every LLM or tool call, the kernel reserves its worst-case cost: input tokens priced at the most expensive rate they could be billed, plus `max_tokens` of output. If that doesn't fit what's left, the call is refused before anything is sent.
- **Several dimensions at once:** money, input tokens, output tokens, number of calls, and a wall-clock deadline that also cuts off calls still running.
- **Sub-agents get a slice.** `run.spawn(jl.Budget(usd=0.25))` carves a budget out of the parent; the sub-agent can't exceed it, and whatever it doesn't use returns.
- **Oversized tool results stay out of prompts,** and a per-call input limit stops runaway context growth.
- **Money is computed in Rust** from a versioned price table of Claude models, with `prices=` for other models. Answers from a server-side fallback are priced at the model that actually answered.
- **Refusals are journaled and replay identically,** and `run.remaining` shows the model what's left.
- **The guarantee has conditions** (spec G2): the price table must be right, the provider must honour `max_tokens`, and tools must declare what they cost. If a provider ever bills more than the reservation, the overspend is charged, flagged in the journal and reported, never hidden.

```python
result = await jl.start(agent, budget=jl.Budget(usd=2.00, minutes=5, steps=50))
result.spent  # {"usd": 1.90, "input_tokens": 25200, "output_tokens": 84000, "steps": 27}
```

### Capabilities and data-flow policy (M3)

- **Tools are called through capabilities** that can only be narrowed: `run.grant(issue_refund).narrow(max_calls=1, args={"amount": jl.at_most(200)})`. Sub-agents get only the capabilities passed to them. `jl.start(grants=[...])` limits which tools a run may use at all.
- **Every value carries a label:** trusted or untrusted, who may read it, tags such as `secret:payroll`, and where it came from. Tools declare their output's label; model output inherits the labels of everything the model read; a tool called with untrusted arguments returns untrusted data.
- **Reading a value has consequences.** `run.reveal(handle)` raises the run's context label, so if your code branches on untrusted text, every later call carries that label. Passing a handle along without reading it keeps the context clean.
- **A declarative policy is checked on every tool call:** `jl.requires_trusted(...)`, `jl.no_flow(...)`, `jl.approve_if_untrusted(...)`. Refusals explain which rule fired and trace the data back to its source. Policies export to a file for review.
- **Checked endorsements:** `run.endorse(value, check=order_belongs_to, ...)` makes a value trusted only if a trusted verifier says so, and only that exact value.
- **MCP tools are pinned when granted.** If a server later changes a tool's description or schema (a "rug pull"), calls are refused until it's granted again.
- **Typed model output** with `run.llm(..., output=PydanticModel)`, using the provider's structured outputs.

Run `python examples/m3_injection_demo.py` to watch a fully compromised model try four injection attacks on a refund agent. One genuine refund goes through; the other three are refused.

**Honest limits:** Jackline is a library, so it can't stop your own code from calling an API directly (spec N1). Best-effort `jl.strict()` in Python and TypeScript refuses or warns on common socket, UDP and subprocess bypasses, and `jackline check` lints agent code, but isolation needs a sandbox. Strict labels refuse some legitimate work: research on a similar design solved about half the tasks an undefended agent did (spec G4). The MCP adapter is tested against fake sessions in this build (see the [MCP guide](docs/guides/mcp.md)); real-model AgentDojo results are in [Benchmarks](docs/benchmarks.md).

### Approvals and crash-safe resume (M4)

- **Approvals are bound to the exact call.** When a policy rule or the agent's code asks for a human, your approver sees a summary the kernel wrote from the real call, with each argument's source. The model's own description is never used. An approval covers that one call only, expires, and runs can be limited in how many they ask for.
- **Runs can pause for a human** (`approver=jl.approvals.pause()`) and continue hours later in another process with `jl.resume(..., approvals={request.id: jl.approve(by="alice")})`. If the call changed in the meantime, the old "yes" doesn't apply.
- **Crash-safe resume.** `jl.resume` re-runs the agent: completed calls return their recorded results, budgets continue where they were, and read-only or idempotent calls cut off by the crash run again with the same idempotency key.
- **An irreversible call cut off by a crash is never re-run automatically.** Its tool's `reconcile` function is asked whether it went through. Without a clear answer, the run stops with status `in_doubt` for a person to settle with `jl.resolve`.
- **Changed code is caught.** Resuming with a different `code_version` is refused unless `allow_code_change=True`, and calls that no longer match are reported, never paired with a stale result, and never run in place of an irreversible call that may have happened.

`python examples/m4_crash_resume_demo.py` kills a payment agent with `os._exit` right after the bank charges an invoice, resumes it in another process, and hits a budget stop: three invoices paid, zero duplicates.

### Agent loops, CLI and docs for coding agents (M5)

- **`run.agent(model, prompt, tools=[...])`** runs a tool-using loop. Every call the model proposes carries the label of everything the model has read, so a model that read an attacker's email can't trigger a tool your policy reserves for trusted decisions. Refusals reach the model in fixed words that never repeat the attacker's text.
- **A CLI:** `jackline runs`, `show`, `explain RUN root#3` (why a call was allowed or refused, with its data sources), `replay` and `verify` (replay recorded runs in CI), `saves` (what the guardrails stopped, including gateway journals), `check` (lint agent code for non-deterministic or unmediated calls, resolving import aliases and common HTTP/model SDKs), and `policy simulate` (re-evaluate a candidate policy over a journal, prototype). Gateway runs use the same journal format, so `runs`, `show` and `saves` inspect them too.
- **Strict mode:** `jl.strict()` in Python and `strict(fn)` in TypeScript guard direct IPv4/IPv6/TCP/UDP and subprocess calls outside Jackline-mediated effects, refusing or warning in `"refuse"`/`"warn"` mode while allowing mediated tools and model adapters.
- **[llms.txt](llms.txt)** is a compact reference for coding agents, and [docs/AGENTS.template.md](docs/AGENTS.template.md) can be copied into projects that use Jackline.
- **CI** runs tests on Linux, macOS and Windows (Python and Node.js), and builds wheels for Linux, macOS and Windows on version tags.

TypeScript: the same runtime on the same kernel, through a native addon ([`typescript/`](typescript)). It has the same guarantees and journal format, so the CLI inspects TypeScript journals; its API is the Python one in camelCase, with [a few deliberate differences](https://fakiolinho.github.io/jackline/typescript/api/#differences-from-python).

Demos: `python examples/m1_replay_demo.py`, `python examples/m2_budget_demo.py`, `python examples/m3_injection_demo.py`, `python examples/m4_crash_resume_demo.py`, `python examples/poppy_personal_agent_demo.py` and `python examples/safety_tour.py` (no API key needed). Add `--html target/safety-report.html` to the safety tour for a Tailwind CSS UI report.

### Personal agents (Poppy)

- **Poppy adapter:** `jl.poppy` maps a company's Poppy `poppy.json` scopes and `scope_hints` (`changes`, `personal_data`) to Jackline tools, labels, policies and approvals. Company output is untrusted and tagged with its domain; `web.disabled` and other channel rules are checked before tools are registered. See the [Poppy guide](docs/guides/poppy.md) and `python examples/poppy_personal_agent_demo.py`.

### Gateway (M6, preview)

`jackline-gateway` runs the kernel as an HTTP server in front of the model provider, so an agent in any language uses Jackline by changing one base URL. It covers OpenAI's Responses, Chat Completions and embeddings APIs, Anthropic's Messages API and Google's Gemini API, streaming included. It adds:

- **Budgets:** hard budgets on nested scopes (platform, organisation, store, conversation), shared across gateways through Redis or PostgreSQL (`[budget_store]`), with crash-reservation settlement.
- **Shadow mode:** a report of what enforcing would have broken.
- **Tool and data-flow policy:** checks on every tool call before the client sees it, with one clear native TOML model ([writing policies](docs/guides/policy.md)). `otherwise = "approve"` holds a tool call while an approval webhook decides that exact call.
- **A journal you can keep under GDPR:** hashes by default; full payloads only where you choose, redacted first; retention and erasure. Gateway calls are recorded in the kernel's shared run journal format (format version `1`), so the `jackline` CLI and Python/TypeScript journal readers inspect them, and `jackline-gateway migrate --journal old.db --out new.db` moves old `jackline-gateway-2` journals with verification.
- **Replay:** recorded runs served back for offline tests.
- **Post-quantum egress:** prefers hybrid post-quantum key exchange (X25519MLKEM768) with providers, records the key exchange of every call in the journal, can refuse calls that aren't post-quantum, and exports the evidence for an auditor (`evidence export`).
- **Tripwires and kill switch:** `[tripwires]` auto-suspends a key on an unapproved model or a burn-rate spike; `[admin]` + `jackline-gateway kill` freeze the gateway or suspend one key, persisted in the journal.
- **Upstream brake hooks:** optional OpenAI spend-limit and Anthropic API-key deactivation calls on freeze/suspend, restoring the previous setting on unfreeze/resume.
- **Observability:** optional `[otel]` OTLP/HTTP export sends OpenInference `LLM` spans, `TOOL` child spans and structured logs per call to any collector, with presets for [Arize Phoenix](https://phoenix.arize.com), Langfuse, LangSmith, Opik, Braintrust, Weave and LangWatch plus generic OTLP (Grafana, Jaeger, SigNoz, Honeycomb, Datadog, Collector); `jackline-gateway report --run RUN` gives a rich post-run timeline with model/tool latency, approvals and an attention list for dangers.
- **Safety tour and UI report:** `python examples/safety_tour.py --html target/safety-report.html` checks the gateway controls and Poppy approvals locally and writes a readable Tailwind CSS report.
- **Framework proof and latency:** `python examples/frameworks/proof.py --html target/framework-proof.html` runs the same LangGraph and Strands agents baseline, in shadow and in enforce, including a budget-stop scenario; `python examples/frameworks/run.py --latency=10` measures gateway overhead across every framework. See the [framework guide](docs/guides/frameworks.md) and one-command [LangGraph](examples/quickstarts/langgraph) and [Strands](examples/quickstarts/strands) starters.
- **Swarm suite:** `python examples/swarms/run.py` runs AutoGen AgentChat Swarm, OpenAI Swarm and Agency Swarm through a triage-to-refunds handoff and checks the injected refund is refused. See the [swarm guide](docs/guides/swarms.md).

It can't stop a tool's side effect from repeating after a crash, because the tools run in the agent's process; the library does that. See the [guide](https://fakiolinho.github.io/jackline/guides/gateway/) and the [spec](docs/spec/gateway.md).

### Developing

Requires Rust (stable) and [uv](https://docs.astral.sh/uv/).

```bash
uv venv --python 3.12 && uv pip install maturin pytest pytest-asyncio pydantic anthropic
```

```bash
.venv/bin/maturin develop --uv && .venv/bin/pytest && cargo test --workspace --exclude jackline-py
```

The TypeScript package needs Node.js 20 or newer:

```bash
cd typescript && npm ci && npm run build && npm run lint && npm run typecheck && npm test
```

| Path | Contents |
|---|---|
| `crates/jackline-core` | Canonical encoding, journal entries and hash chain, price table, the run state machine |
| `crates/jackline-budget` | The budget ledger (property-tested) |
| `crates/jackline-policy` | Labels, policy rules and capability constraints |
| `crates/jackline-journal` | SQLite journal store |
| `crates/jackline-py` | Python binding (PyO3) |
| `crates/jackline-node` | Node.js binding (napi-rs) |
| `crates/jackline-gateway` | The HTTP gateway (`jackline-gateway serve`, `report`, `replay`, ...) |
| `typescript/` | The TypeScript package: `src/` (the host runtime), `test/`, `examples/`, and the napi-rs loader in `native/` |
| `python/jackline` | The Python package, including the CLI (`jackline/cli.py`) |
| `tests/`, `examples/` | Python tests and demos |

## What's here

| Path | What it is |
|---|---|
| [`docs/spec/guarantees.md`](docs/spec/guarantees.md) | The guarantee specification: what Jackline promises, what it doesn't, and how each promise will be tested. |
| [`docs/spec/python-api.md`](docs/spec/python-api.md) | Draft of the Python API: runs, handles and labels, tools and capabilities, policies, approvals, budgets, resume and replay, with a full example. |
| [`docs/spec/kernel-architecture.md`](docs/spec/kernel-architecture.md) | Draft of the Rust kernel architecture: the effect protocol, call identity, labels, budget ledger, policy engine, journal, bindings, performance targets and the build order for the prototype. |
| [`docs/spec/gateway.md`](docs/spec/gateway.md) | The gateway spec (M6): what a gateway can and can't enforce, its work items, and what's built. |
| [`docs/why-jackline/agent-incidents.md`](docs/why-jackline/agent-incidents.md) | Real public agent incidents from the last year and the Jackline control that addresses each failure mode. |
| [`docs/production-readiness.md`](docs/production-readiness.md) | The road to production: what "production-ready" means for Jackline and what's left. |
| [`docs/competitors.md`](docs/competitors.md) | Jackline against its closest competitors (Nudge, BAML, Chidori, ETAS, CaMeL), promise by promise, from reading their source code and papers. |
| [`reports/Kedge language due diligence.md`](<reports/Kedge language due diligence.md>) | Due-diligence report: competitors, demand, feasibility, name check, adoption lessons and research papers. Explains why Jackline is a library first rather than a new language. Written under the earlier working name, "Kedge". |
| [`research_notes/`](research_notes) | The underlying research notes, with sources. |

## Decisions so far

- **Library first.** Developers keep writing agents in Python; a Jackline language comes later only if the library is adopted.
- **Conservative data-flow labels first,** with quarantined extraction (W6: tool-less extraction into `untrusted_typed` fields) as the first piece of a CaMeL-style planner/quarantine split.
- **Local SQLite journal first, then Temporal** as the first durable backend.
- **Policy written in Python first,** exportable to a reviewable policy file later.
- **Strict by default,** with a clear explanation for every refusal.
- **Name: Jackline,** replacing the working name "Kedge", which other AI agent projects already use.
- **MIT core, open-source first.** Everything shipped in this repository is MIT-licensed and stays complete for an individual developer or solo operator on one project/gateway: runtime safety, policy lifecycle, approvals, local DevTools, evals/annotations, online guardrails, W6 extraction and framework recipes. A future commercial product is for teams/organisations: a separate additive control plane (multi-team tenancy, SCIM/org roles, fleet governance, shared review/eval services, long-lived compliance/WORM and enterprise integrations), consuming the same open formats rather than gating the library.
- **MIT licence.**

## Open questions

- Target design partners and packaging for the future control plane.
- How Jackline relates to BAML and Nudge.

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) and the [Code of Conduct](CODE_OF_CONDUCT.md). Report security problems privately, as described in [SECURITY.md](SECURITY.md). Releases follow [RELEASING.md](RELEASING.md), and changes are listed in [CHANGELOG.md](CHANGELOG.md).

## Licence

[MIT](LICENSE)
