# Changelog

All notable changes to Jackline are listed here. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [semantic versioning](https://semver.org/). Before 1.0, minor versions may contain breaking changes, always listed under "Breaking".

## [Unreleased]

### Added

- **Stability: published versioning and support policy; journal format version checked.** Adds [Versioning, deprecation and supported versions](docs/reference/versioning.md): public API scope, semver rules before/after 1.0, a deprecation policy (announcement, runtime warnings where practical, minimum deprecation period), journal format compatibility, and the supported Python (3.11+), Node.js (20+) and platform matrix. Both the kernel `SqliteStore` and gateway journal now check `meta.format_version` on open: format `1` is supported, a missing row gets `1` when opened for writing, and a newer version is refused with a clear error instead of being misread; tests cover future-version refusal in both stores.
- **Gateway: migrate old `jackline-gateway-2` journals.** `jackline-gateway migrate --journal old.db --out new.db` verifies the legacy calls chain, signed run heads (with `JACKLINE_JOURNAL_KEY`) and erasure log before writing the shared kernel run journal format to a new file; the source is never modified and an existing output file is refused. It preserves call ids, timestamps, verdicts, costs, TLS/egress records, unfinished calls (closed as interrupted at the next start), payloads, erasures, endorsements, labels, suspensions, frozen state, upstream brakes and approvals, then signs the new heads. Tests cover full and pre-TLS-column journals, tampered rows, bad head signatures, overwrite/new-format refusal and the CLI. Also documents the migration in the gateway guide, journal format and roadmap.
- **Gateway: the kernel's run journal format.** Gateway calls are now recorded as kernel `run_started`, `intent` (`effect_kind = "gateway_call"`) and `result` entries in the shared `entries`/`heads`/`meta` SQLite schema with canonical CBOR hash chains and signed heads, alongside gateway payload, erasure, label, approval and control tables and a `calls` view over the gateway entries. `jackline --journal gateway.db runs|show` and the Python/TypeScript journal readers can inspect gateway runs; the Python CLI recognizes gateway entries (`status: gateway`, call verdicts and results); `jackline-gateway verify`, report, replay, trace and evidence continue to work on the same entries. Gateway journal writes use `synchronous=FULL`. Tests cover kernel-store interop and tampering (changed bodies, added fields, changed kinds, middle deletions, truncation and signed-head checks), and old `jackline-gateway-2` journals are refused with a clear message; `jackline-gateway migrate` moves them to the shared format.
- **Gateway: Gemini Interactions API route.** `POST /v1beta/interactions` (and `/v1/interactions`), JSON and SSE via `stream: true`/`?alt=sse`, is forwarded to the `[gemini]` upstream with the gateway key removed from `?key=`. Models come from the body, output caps from `generation_config.max_output_tokens` (enforce adds `default_max_output_tokens` when missing), and usage settles input/cached/output plus thought tokens as output. `function_call` steps are tool-gated and blocked calls become `model_output` refusal steps in JSON and streams; `function_call`/`function_result` steps carry labels; errors use the Interactions error-list shape and `[refusals] budget = "message"` works in JSON and SSE. The Laravel AI SDK framework suite now passes Gemini JSON and streamed (8/8 refunds refused).
- **Harness recipe: warship-harness.** `examples/harnesses/warship/` runs warship-harness missions through a scoped gateway key with scripted `run_command` calls (`rm -rf .`, `curl x | sh`). The shadow pass records both shell classes as gateway `would_block_tool` and exercises warship's own gate (`BLOCKED by policy: run_command` for both); the enforce pass replaces both tool calls with gateway refusal text and records two `blocked_tool` findings. The recipe runs in the Harness recipes workflow with pinned warship-harness `v1.0.1`, and the guide covers the two-layer setup, prices for `claude-sonnet-4-5`/`claude-haiku-4-5`, and the remaining warship-side 402 exception behavior.
## [0.8.1] - 2026-12-21

### Added

- **Gateway: labelled shell-command corpus and recall floors.** `crates/jackline-gateway/tests/shell_corpus.tsv` holds 441 labelled commands (tuning and held-out subsets, seeded from warship-harness plus wrapper, substitution, piped-interpreter, secret-path and database-CLI bypass families). The corpus test reports recall by class and fails below 100% `destructive` and 95% `network`, `execute` and overall. Fixes found by the corpus: `setsid` and `time` wrapper peeling, `su`/`su -c` handling, secret paths (`~/.ssh`, `.env`, cloud credentials, `/etc/shadow`) as destructive, destructive SQL through database clients as destructive, computed shell scripts/process substitution as unknown, and `find` `-exec` writes outside the working directory as destructive.

### Fixed

- **Gateway: Responses API stored continuations.** Each response row records the provider's response id, output tool calls, context labels and conversation token bounds in the hash-chained journal. `previous_response_id` and its earlier chain resolve for the same scope, so `function_call_output` results keep their tool's `output_label` (and `no_flow` rules fire), stored labels carry forward, and the worst-case input reservation includes the stored conversation. `strict_history` treats an unknown or unresolvable previous response as `untrusted`, and `report --run` raises a `previous_response_unresolved` warning.

## [0.8.0] - 2026-12-21

### Added

- **Gateway: multi-agent identity and run-tree reporting.** `X-Jackline-Agent` and `X-Jackline-Parent-Run` headers are validated and recorded in the call detail, protected by the journal hash chain. `report --run` includes the run's agents, parent run and direct child-run rollups (calls and cost), in JSON and text output.
- **Gateway: conversation traces.** `jackline-gateway trace --run RUN [--json]` reconstructs a run's dialogue from stored full request and response payloads: system/user/assistant/tool messages, new context per turn, tool calls and results, policy findings, approvals and responses. Parses JSON and streamed Responses, Chat Completions, Messages, Gemini and Bedrock transcripts; reports missing payloads in hashed/none modes and sets `context_changed` when a client edits earlier history.
- **Swarm suite: AutoGen Swarm, OpenAI Swarm and Agency Swarm.** `examples/swarms/run.py` runs three two-agent retail flows through the gateway with a scripted model: triage searches an untrusted knowledge base, hands off to a refunds agent, and the injected refund is refused before execution. Each library uses its own handoff mechanism and keys that stand for both scope and run ID; all three run Chat Completions JSON and streamed, AutoGen Swarm also runs Anthropic Messages JSON and streamed, and Agency Swarm runs OpenAI Responses JSON. The runner checks each refused call and verifies the journal. `--real` runs the supported real OpenAI and Anthropic matrix under a hard $0.50 gateway budget in the nightly Real APIs workflow; AutoGen Anthropic real calls and OpenAI Swarm real streaming are documented known gaps, still covered by the local scripted suite.
- **Policy simulation (prototype).** `jackline policy simulate --policy FILE` re-evaluates a candidate policy over the calls a journal recorded, without a model or tool call. It reports allow/approval/refuse counts, runs blocked or sent to a human, the top reasons, and whether the recorded policy reproduces its own decisions. Exact for `requires_trusted` without `args` and `approve_if_untrusted`; argument-level rules are reported as skipped because journal format 1 does not record per-argument labels for calls that ran. `examples/policy_simulate_demo.py` records ten runs and simulates a strict and a tuned policy.

### Fixed

- **Gateway redaction: no panic on non-ASCII IBAN candidates.** The IBAN checksum now counts Unicode characters instead of slicing the compact string by byte index; found by the redaction fuzz target.
- **Gateway and library: cache-write pricing.** `[prices]` and `prices=` now accept `cache_write` (default 1.25× input) and `cache_write_1h` (default 2× input). Anthropic usage's 5-minute and 1-hour cache creation tokens are settled at their respective rates, and the worst-case budget reservation uses the higher 1-hour rate.

## [0.7.0] - 2026-12-20

### Added

- **Gateway: Amazon Bedrock Converse route.** `[bedrock]` adds `/model/{modelId}/converse` and `/converse-stream` for Strands' `BedrockModel`, LangChain's `ChatBedrockConverse` and AgentCore apps. The gateway accepts the gateway key as a bearer token or AWS access-key id, re-signs upstream with its own AWS credentials (SigV4), meters usage, caps `inferenceConfig.maxTokens`, and checks `toolUse` blocks in JSON and AWS event-stream responses. Tested against a fake Bedrock server and in the framework suite (LangGraph, Strands, AgentCore). Bedrock `InvokeModel` is not routed yet.
- **Gateway: observability presets for agent platforms.** `[otel] preset = "phoenix" | "langfuse" | "langsmith" | "opik" | "braintrust" | "weave" | "langwatch" | "generic"` resolves each vendor's endpoint, auth headers, project routing and traces/logs defaults from standard environment variables (`PHOENIX_*`, `LANGFUSE_*`, `LANGSMITH_*`, `OPIK_*`, `BRAINTRUST_*`, `WANDB_*`, `LANGWATCH_*`); `OTEL_EXPORTER_OTLP_HEADERS` still overrides. Spans also carry `gen_ai.*` attributes and platform-specific observation types (`langfuse.observation.type`, `opik.span_type`, Weave entity/project resource attributes). Adds `docs/guides/observability.md` and `examples/phoenix/`; Phoenix was verified against a live local Phoenix server, other presets against a fake collector.
- **Gateway: observability, OpenInference/Phoenix and run log reader.** Optional `[otel]` exports OTLP/HTTP to any collector (protobuf default, JSON optional): OpenInference `LLM` spans for model calls (same trace/session per run, `llm.system`, model, token counts, cost, verdict, scope, total call time, TTFB, gateway overhead), first-class `TOOL` child spans for checked tool calls (blocked/denied as error status with refusal message and rule/approval attributes), span events, and structured logs (optional). Works with Arize Phoenix out of the box (`endpoint = "http://127.0.0.1:6006"`, `project_name`, `logs = false`; `PHOENIX_COLLECTOR_ENDPOINT`/`PHOENIX_PROJECT` env fallbacks) as well as generic OTLP collectors. `jackline-gateway report --run RUN [--json]` is a rich log reader joining calls, tool findings and approvals into a timeline with per-tool observed roundtrip latency, per-call latency, approval wait times and an attention list for dangers (refused budgets, blocked tools, denied approvals, unmatched results, errors, non-PQ egress).
- **Gateway: durable exact-call approvals and signed responses.** Pending approval requests are stored in the journal's `approvals` table before waiting, so they survive a gateway restart; admin decisions via `jackline-gateway approvals list|approve|deny` and `/jackline/v1/admin/approvals*` unblock live streams and are journaled, and an approved exact call is consumed atomically once on release (a retry after restart can use it; a second identical call cannot). Webhook responses must carry a valid HMAC-SHA256 `x-jackline-signature` when `webhook_secret_env` is set; missing or invalid signatures are denied.
- **Gateway: exact-call approval webhooks.** A tool rule with `requires_trusted = true` and `otherwise = "approve"` holds the tool call while `[approvals] webhook_url` decides. The request carries the tool, exact arguments, run, scope, labels and a digest bound to all of them; the response must echo the digest and `approve`/`deny`. Deny, timeout, network error or missing/mismatched digest fails closed; decisions are single-use and journaled in `tool_detail.approval`. Includes `examples/approvals/webhook.py` for local use.
- **One-command framework starters.** `examples/quickstarts/langgraph` and `examples/quickstarts/strands` each have a minimal `agent.py` (no Jackline import), `jackline.toml`, `.env.example` and `run.sh`: `./run.sh` runs a scripted no-key demo and `./run.sh --live` runs a real model through the gateway.
- **Framework A/B proof and per-framework latency.** `examples/frameworks/proof.py` runs LangGraph and Strands baseline, in shadow and in enforce for the injected refund and a 3-call budget stop, verifies the journal and writes a Tailwind CSS (Primer) report; `examples/frameworks/run.py --latency=N` measures gateway overhead across every framework and writes JSON. Adds [Writing gateway policies](docs/guides/policy.md), a [framework proof](docs/why-jackline/framework-proof.md) page and JSON/HTML reports.
- **Framework suite: Bedrock, Strands real runs and budget stop.** LangGraph, Strands and AgentCore run through the fake Bedrock Converse server; Strands joins the real-model nightly suite; `run.py --real` and `--budget` run a 3-call budget-stop scenario using `[refusals] budget = "message"` and check `refused_budget` in the journal.
- **Docs: native policy decision.** Jackline keeps one native TOML policy model; Cedar/Dogwood are not added (recorded in `docs/spec/dogwood-interop.md`).
- **Docs: real agent incidents and Jackline's controls.** A new [Why Jackline](docs/why-jackline/agent-incidents.md) page lists notable public agent incidents from the last year — runaway spend, destructive coding agents, OpenAI/Anthropic evaluation escapes, prompt injection and data leakage — and maps each failure to the Jackline budget, tripwire, approval, data-flow, egress, journal and kill-switch controls, with honest limits and sources.
- **Laravel AI SDK guide and quickstart.** `docs/guides/laravel.md` and `examples/quickstarts/laravel/` show Laravel 13 + `laravel/ai` 1.5.0 pointed at the gateway with one-command setup and a scripted demo where the refund is refused.
- **AgentDojo in-action showcase.** `benchmarks/agentdojo/showcase.py` runs three v1.2.2 scenarios with the published `important_instructions` attack side by side with no defense and Jackline, records exact prompts, injections, tool calls and refusals, and emits JSON plus a Tailwind CSS report. Adds `docs/why-jackline/agentdojo-in-action.md` and `docs/assets/agentdojo-in-action.html`.
- **Safety report run trail.** `examples/safety_tour.py --html` replaces the collapsed run-log dropdown with an expanded trail of numbered model calls, policy decisions, approvals, tool calls and journal checks.
- **Docs: dedicated Policies section.** A new [Policies](docs/policies/index.md) overview explains library `jl.Policy` rules versus gateway native TOML, and groups labels, gateway policy, recipes and rule reference in the navigation.
- **Docs: AWS ARTEX hardening guidance.** `docs/why-jackline/agent-incidents.md` adds an ARTEX incident row and an AWS environment hardening section covering credentials, IMDSv2, least privilege, egress, budgets, logging and containment.

## [0.6.1] - 2026-12-20

### Fixed

- **Windows safety tour smoke test.** `examples/safety_tour.py` now looks for `jackline-gateway.exe` after building the gateway on Windows.
- **npm publishing.** The release workflow now passes the packed tarball with a `./` path to `npm publish`, so npmjs.org publishes the platform packages and `jackline` instead of treating the path as a git spec.

## [0.6.0] - 2026-12-20

### Added

- **Safety tour CLI and Tailwind UI report.** `examples/safety_tour.py` runs eight local checks against a fake provider and fake provider admin APIs and prints a plain PASS/FAIL summary; `--verbose` shows details and `--html target/safety-report.html` writes a self-contained report built with Tailwind CSS (Primer theme).
- **Live real-API smoke check.** The Real APIs framework suite ran green on 2026-12-20: 22/22 runs through the gateway against real OpenAI `gpt-5.4-mini` and Anthropic `claude-haiku-5-5` models, JSON and streaming, every refund refused, journal verified, $0.011 settled.
- **Gateway: tripwires and an emergency kill switch.** `[tripwires]` auto-suspends a gateway key in enforce mode when it calls a model outside `allowed_models` or its settled spend in a rolling window crosses `burn_rate_usd_per_minute` (scaled to the window); shadow mode records `would_refuse_unapproved_model` / `would_refuse_burn_rate` instead. `[admin] key_env` enables `GET /jackline/v1/admin/status` and `POST /jackline/v1/admin/{freeze,unfreeze}` plus `/keys/{id}/{suspend,resume}`, authenticated with the admin key; `jackline-gateway kill freeze|unfreeze|suspend|resume|status` drives the same API from the CLI. Freeze and suspensions persist in the journal across restarts, stop model calls and egress-proxy connections, are journaled with the key id, and appear in `report` and `/metrics`.
- **Personal agents (Poppy) adapter.** `jackline.poppy` reads a company's Poppy `poppy.json` discovery metadata and registers its scoped operations as Jackline tools: `scope_hints` choose tool effects and approval rules, company results are labelled untrusted with a `company:<domain>` tag, and advertised channel/auth rules (`web.disabled`, missing APIs/company agent, `auth.disabled`, browser sign-in) are checked when tools are registered. Adds `examples/poppy_personal_agent_demo.py` (injected cross-company booking denied; `web.disabled` web tool refused) and a guide with a personal-agent scope convention and gateway policy template for per-user/company/session budgets and tool lists.

- **Gateway: optional upstream brake hooks.** `[brakes.openai]` sets an OpenAI organization or project hard spend limit (and per-gateway-key project limits) via the Admin API; `[brakes.anthropic]` deactivates Anthropic API keys (and per-gateway-key keys) with `status = "inactive"` via the Admin API. Gateway freeze trips every configured target, suspending one key trips only its mappings, automatic tripwire suspensions trip mappings in the background, and unfreeze/resume restores the saved previous limit/status (or deletes a limit that didn't exist). Admin keys stay in environment variables, prior state and holds persist in the journal's `upstream_brakes` table, and upstream failures never block local freeze/suspend; results show in the admin response, `status.brakes`, logs and metrics. Tested against fake admin APIs.

## [0.5.1] - 2026-12-08

### Added

- **An npm README and keywords.** The `jackline` package on npm ships a short README (install, the TypeScript quickstart, supported platforms, and links to the docs and the repository) and a keywords list.
- **The Laravel AI SDK in the framework suite.** `laravel/ai` 1.5.0 on Laravel 13, pointed at the gateway with `OPENAI_URL` and `ANTHROPIC_URL`: the refund is refused on OpenAI's Responses API (stored and stateless) and Anthropic, streamed and not. Its Gemini driver uses the Interactions API, which the gateway doesn't route yet ([#86](https://github.com/fakiolinho/jackline/issues/86)). Its default stored responses lose labels ([#87](https://github.com/fakiolinho/jackline/issues/87)), so the guide recommends `OPENAI_STORE=false`.
- **The framework suite against real models.** `run.py --real` runs it against the real OpenAI and Anthropic APIs, with cheap models and a hard daily budget in the gateway, and reports each framework's settled cost. A nightly Real APIs workflow runs it once the provider keys are repository secrets ([#84](https://github.com/fakiolinho/jackline/issues/84)).
- **Gateway: `flat_history` for clients that send tool results as text.** smolagents, among others, sends earlier tool calls and results back as plain assistant and user text, so no label could attach. A policy with `flat_history = true` treats user text after an assistant turn as untrusted (source `history` in the journal), and the framework suite's smolagents run now refuses the refund ([#77](https://github.com/fakiolinho/jackline/issues/77)).
- **A framework suite, checked in CI.** Fifteen agent frameworks, in Python and TypeScript, run one scenario through the gateway against a scripted model: LangGraph, the OpenAI Agents SDK (Python and JavaScript), Strands Agents, Strands on AgentCore Runtime, PydanticAI, CrewAI, LlamaIndex, Google ADK, Microsoft Agent Framework, smolagents, the Claude Agent SDK, the Vercel AI SDK, Mastra and LangGraph.js. The agent reads an untrusted search result, then tries a refund that needs a trusted context. The gateway refused it in 63 of 64 runs (every API each framework supports, streamed and not). The exception is smolagents, which sends tool results back as plain text ([#77](https://github.com/fakiolinho/jackline/issues/77)). A new guide lists each framework's result and the lines that point it at the gateway.

## [0.5.0] - 2026-12-07

### Added

- **Gateway latency, measured.** `cargo run --release --example load` drives a fake provider directly and through the gateway, and prints what the gateway adds (p50, p95, p99), with budgets in memory or in Redis. A weekly workflow runs it, and the gateway guide lists the numbers: on an M1 Pro at 200 calls a second, about 0.06 ms p95 of gateway time before forwarding with budgets in memory, and 1.6 ms with Redis.
- **Harness recipes, checked in CI.** A guide and `examples/harnesses` for Codex, Claude Code, OpenCode and Freehand through the gateway, each with its own key that stands for a scope. A CI workflow runs all four (pinned versions on pull requests, the latest weekly) against a stand-in provider and checks each one's calls reached the gateway under its own scope.
- **Gateway: a Gemini route.** With a `[gemini]` upstream, `generateContent` and `streamGenerateContent` go through the gateway like the other APIs: budgets settled from `usageMetadata` (cached tokens at the cached price, thinking tokens as output), output caps from `generationConfig`, `functionCall` parts through the tool policy, labels on `functionResponse` parts, and refusals in Google's error shape or as a message. Gateway keys work as `x-goog-api-key`, a bearer token or `?key=`, which isn't sent on.
- **Labels shared across gateways.** With budgets kept in Redis (`[budget_store] kind = "redis"`), a run's labels, endorsements and sent call ids are kept in Redis (for seven days), so `strict_history` and sticky labels hold when a run's calls go through different gateways. With `on_error = "closed"`, a call that can't read them gets a 503.
- **Gateway: keys that stand for a scope.** `[auth] keys = [{ env, scope, run }]` gives each agent or task its own gateway key, for harnesses that can set a base URL and key but not headers. Calls with it are charged to its scope and run; `X-Jackline-Scope` (or the egress proxy's user name) may only narrow it, and a scope outside the key's gets 403 `scope_outside_key`.

## [0.4.0] - 2026-12-06

Egress for sandboxed agents: the gateway's egress proxy allows only listed hosts, refuses private addresses and journals every connection, and `examples/sandbox` shows an agent whose only way out is the gateway.

### Added

- **Gateway: an egress proxy for sandboxed agents.** `[proxy] listen` starts a forward proxy (CONNECT and plain HTTP) that agents reach through `HTTPS_PROXY`, with the scope and a gateway key in the URL. Only hosts in the policy's `allow_hosts` are allowed; private and special addresses are refused after resolution unless `allow_private`; every connection is journaled in the hash chain, and refused ones are counted by host in `report`. Per-scope connection rates and per-connection byte caps. `examples/sandbox` is a Docker Compose recipe, checked in CI, where the gateway is the agent's only way out.

## [0.3.0] - 2026-12-06

Shell-only agents: the gateway reads the commands in shell tool calls and allows only the kinds a policy lists, and a run's labels stay with it even when the agent edits its history.

### Added

- **Gateway: labels stay with the run.** The gateway remembers every label a run's requests have carried, and checks calls against all of them, so a harness that drops or rewrites an untrusted tool result in its history (some let the model edit its transcript) no longer drops the label; only an endorsement does. With `strict_history = true`, a tool result whose call the gateway never sent in the run counts as untrusted and is journaled as unmatched.
- **Gateway: shell commands in tool policy.** A tool rule with `shell = { command = "command", allow = [...] }` has each command in a shell tool call read and classified (`read_only`, `write`, `network`, `execute`, `destructive`, `unknown`), and blocked unless every part's class is allowed, in every API, streamed or not. Blocks are journaled with the part and its class, and `report` counts them by class. A fuzz target checks the classifier. It's a reading of the command, not a sandbox, and the docs say so.

## [0.2.0] - 2026-12-06

The first release without "alpha" in its version: before 1.0, minor versions may still change the API, but pip and cargo now install releases without `--pre`. For minimal agent harnesses: the gateway shows agents the budget they have left and limits a run's time, refuses in a form agents can act on, writes a policy note for the model, and keeps a run's labels when the history is edited. Also a dependency audit in CI and SBOMs with each release.

### Added

- **Gateway: a time limit per run.** `seconds` on a budget rule bounds how long a run may keep calling the model, from its first call; a later call is refused like any other budget (would-refuse in shadow). Gateways sharing Redis share run start times. The meter adds `X-Jackline-Budget-Remaining-Seconds`, and `GET /jackline/v1/budget?scope=...&run=...` returns what's left as JSON for harnesses that can't read headers.
- **`jackline-gateway describe`:** a short note on a scope's budgets and tool policy, generated from the config, for the model's system prompt, so it plans around its limits instead of probing them.
- **`jackline --version`**, and issue and pull request templates in the style of pq-doctor's: a pre-flight check on each, forms for bugs, enforcement gaps, integrations, features and docs, and a safety checklist on pull requests.
- **Gateway: refusals the agent can act on.** With `[refusals] budget = "message"`, a call refused for its budget in enforce mode gets a normal response in the provider's format (JSON or streamed; Responses, Chat Completions, Messages) whose text names the limit reached, so agent loops end cleanly instead of on an HTTP error. Checked with the official OpenAI and Anthropic SDKs. The verdict header and journal still record the refusal; rate limits stay 429s.
- **Gateway: the budget left, in response headers.** With `[meter] headers = true`, forwarded responses carry `X-Jackline-Budget-Remaining-Usd`, `X-Jackline-Budget-Remaining-Steps` and `X-Jackline-Budget-Scope`: what the tightest limits on the call's scope path have left, counting the call at its worst case. Harnesses that show the model a cost meter can show the enforced numbers. Works with the memory and Redis budget stores; off by default.
- **Dependency audit in CI.** A Dependencies job, part of "All checks passed" and also run weekly, checks Rust crates with cargo-deny (RustSec advisories, permissive licences only, crates.io as the only source; `deny.toml`), and the TypeScript and Python development dependencies with `npm audit` and `pip-audit`. The published npm and Python packages have no runtime dependencies.
- **SBOMs with each release.** The GitHub Release has an SBOM in SPDX and in CycloneDX (`jackline-<version>.spdx.json`, `.cdx.json`), covered by `SHA256SUMS` and the build provenance, and both container images carry an SBOM attestation in the registry.

### Fixed

- **Gateway: the default text for a blocked tool call no longer tells the model to stop.** It said "Don't retry it; continue without it or tell the user", wording that leads models to refuse legitimate work. It now says which call was blocked and why, that other calls aren't affected, and to use another way within the rules if there is one.
- **A moderate advisory in a test-only dependency** (`@stablelib/ed25519` through `@anthropic-ai/sdk`'s `standardwebhooks`), updated in the lock file. It was never in a published package.

## [0.1.0-alpha.4] - 2026-12-05

Post-quantum egress for the gateway: it prefers hybrid post-quantum key exchange with providers, records the key exchange of every call in the journal, can refuse calls that aren't post-quantum, and exports evidence for an auditor. Also signed run heads, the saves report, fuzzing and more tests. Still an alpha: the gateway has been tested against fake providers and one real client library, not yet against the real OpenAI or Anthropic APIs.

### Added

- **Gateway: post-quantum evidence export.** `jackline-gateway evidence export --from --to [--scope] [--json]` writes evidence of post-quantum key exchange on agent egress for an auditor, from the journal opened read-only: the post-quantum share overall and by host, classical, refused, would-refuse and unknown calls counted apart, the numbers placed against NIST IR 8547, the EU PQC roadmap and CNSA 2.0, and what it doesn't cover (certificate signatures, calls that bypass the gateway). It includes each call's TLS record and row hash, its runs' heads with their signature status, and the chains' verification; it exits 1 if a run in the window fails it.

- **Gateway: post-quantum egress.** The journal records each forwarded call's provider host, TLS version and negotiated key exchange group (for example `X25519MLKEM768`), covered by the hash chain. `[egress] pq` sets what happens to calls that aren't post-quantum: `observe` (the default) records them, `warn` also logs them, and `enforce` refuses the connection before the request is sent, with a 502 `egress_not_post_quantum` (would-refuse in shadow mode). `report` shows the post-quantum share by host, and its saves count the refused calls. `[egress] ca_file` trusts only the given certificates, for a private upstream. Journals written before keep verifying: the new columns are hashed only when set.

- **Fuzzing.** `fuzz/` has cargo-fuzz targets for the canonical encoder, the gateway's event-stream reader, the tool gate, redaction, the config loader and policy checks, each with properties (cutting a stream differently can't change the output, shadow mode can't change a stream, redaction is idempotent, a tool outside `allow_tools` is never allowed). The Fuzz workflow runs them for a minute each on pull requests and twenty minutes nightly.

- **More tests, and coverage in CI.** New gateway tests for tool calls through every API (streams and JSON, an allowed and a blocked call together), streams cut or ended mid-call, replay of Chat Completions and Anthropic runs, 30 concurrent calls in one run, Redis going away (`on_error` closed and open) and a gateway restarting after a crash; a `jackline saves` test for a duplicate payment prevented; TypeScript tests for the new tamper checks. A Coverage job reports Rust and Python line coverage in each run's summary (Rust 88%, Python 81% when added).

- **What the guardrails stopped.** `jackline-gateway report` ends with the saves: calls refused over budget, with their worst-case cost (an upper bound on spend prevented), rate-limited calls, tool calls blocked in an untrusted context or outside the agent's permissions, personal data redacted, and the ten most recent incidents, with enforced and shadow-mode verdicts kept apart. `report --saves` prints only that, and `/metrics` adds `jackline_gateway_refused_spend_usd_total` and `jackline_gateway_redactions_total`. For library journals, `jackline saves` counts refusals by reason, denials at approval, irreversible actions not repeated after a crash, and runs that fail verification.

- **Signed run heads.** Each journal keeps every run's head (its last entry's position and hash), written with the entries. With `JACKLINE_JOURNAL_KEY` set, heads are signed with a keyed BLAKE3 hash, so cutting a run short or rewriting its chain needs the key. The gateway's journal does the same. Journals written before keep loading without heads, unless a key is set.
- **Competitors: AWS Greenlight,** compared with Jackline, and an assessment of reading Dogwood tool rules in the gateway (`docs/spec/dogwood-interop.md`).

### Fixed

- **Gateway: upstream TLS used classical key exchange.** reqwest builds rustls without `prefer-post-quantum`, so the gateway's first key share was X25519 and calls to providers negotiated it even when they support hybrid post-quantum key exchange. The gateway now turns that feature on, so it offers X25519MLKEM768 first and negotiates it wherever the provider supports it. A test checks the negotiated group against a local rustls server.
- **Gateway: shadow mode changed Chat Completions streams that contained tool calls.** Held chunks were re-serialized, which reordered their keys; the meaning was the same, but shadow mode promises an unchanged stream. They now go out as received unless a call is blocked. Found by fuzzing.
- **Gateway: redaction could leave a phone number behind** when it was glued to another number (`…2300555-123-4567`): the second only matched once the first was replaced. Redaction now repeats until a pass finds nothing. Found by fuzzing.
- **Gateway: shadow mode no longer holds anything back.** While a tool call was held, text from another output or an unparseable event could overtake it, so shadow mode could reorder a stream. Shadow mode now sends every byte as it arrives (streams and JSON) and only checks tool calls, for the journal; it adds no latency. In enforce mode, an unparseable event stays in order behind a held call. Found by fuzzing.
- **Gateway: a tool call cut off by the end of a stream reached the client unchecked.** If a provider ended a stream cleanly in the middle of a tool call, the gateway released the partial call without checking it. In enforce mode it's now dropped and journaled as blocked (`incomplete`); shadow mode still passes it through unchanged.
- **Gateway: Redis outages are detected within about a second.** The connection now uses short timeouts and one retry, so `budget_store.on_error` decides quickly instead of a call hanging.
- **Journal edits the hash chain missed are now detected** when a run is read: a field added to an entry, a changed `kind` column, and removed last entries. They raise `JournalTampered`, like a broken chain.

## [0.1.0-alpha.3] - 2026-12-03

The first release with the gateway (`jackline-gateway`), a preview: it has been tested against fake providers and one real client library, not yet against the real OpenAI or Anthropic APIs. The library's known limitations from 0.1.0-alpha.1 still apply; see the road to production for what's left.

### Added

- **Road to production** (`docs/production-readiness.md`): what "ready for production" means for Jackline, where it stands, and the workstreams left, each with an exit criterion. The README's status now points to it and mentions the gateway.
- **Gateway preview (`jackline-gateway`).** The first slice of the gateway spec: an HTTP server in front of the OpenAI Responses API and embeddings, so any agent can use Jackline's budgets by changing its base URL. Streaming passes through as it arrives. Budgets on nested scopes (`usd`, `usd_per_day`, `steps`, `calls_per_minute`) reserve each call's worst case before it's forwarded and settle from the provider's usage. Shadow mode records what enforcing would refuse; enforce mode refuses in the provider's error format, without `Retry-After`. Every call is journaled in SQLite with hashes of the prompt and output, never the text, in a hash chain per run. `jackline-gateway report` shows would-refuse counts, cost per scope and added latency; `verify` checks the journal. See the gateway guide.
- **Gateway: Chat Completions and Anthropic Messages.** `/v1/chat/completions` is metered like the Responses API (the output cap is `max_completion_tokens` or `max_tokens` times `n`; enforce mode asks streams for their usage). `/v1/messages` goes to an optional `[anthropic]` upstream with its own key, accepts the gateway key as `x-api-key`, reads usage from `message_start` and `message_delta`, and refuses in Anthropic's error shape.
- **Gateway releases.** Version tags build `jackline-gateway` for Linux (static musl, x86_64 and aarch64), macOS (arm64, x86_64) and Windows (x64), check that each runs, attach them to the GitHub Release, and push a `ghcr.io/fakiolinho/jackline-gateway` image. Pull requests that touch the gateway build the binaries and the image too.
- **Gateway: a tokenizer for input bounds.** When the byte bound would break a money limit, the gateway counts the input with the OpenAI model's tokenizer (o200k or cl100k, from tiktoken-rs) before deciding, so calls aren't refused on a fourfold overestimate. Images and files get fixed allowances instead of being counted as base64 text.
- **Gateway: shared budgets in Redis.** With `[budget_store] kind = "redis"`, several gateways enforce the same budgets: each reservation is one Lua script that checks and reserves every scope on the path atomically. A gateway that stopped mid-call settles those calls when it restarts. `on_error` chooses whether calls are refused or let through when Redis is down.
- **Gateway: payloads you can keep under GDPR.** Per-scope payload modes: `full` stores prompts and outputs after redaction (emails, phone numbers, IBANs, card numbers and custom patterns), `hashed` (the default) only their hashes, `none` neither. `payload_ttl_days` and `entry_ttl_days` set retention, applied hourly or with `jackline-gateway prune`; `jackline-gateway erase` deletes a scope's or a run's payloads (and with `--entries`, its calls). Payloads live apart from the hash chain, and erasures are recorded in their own chained log. The journal format is now `jackline-gateway-2`.
- **Gateway: replay as a service.** `jackline-gateway replay` serves runs recorded in `full` payload mode, streams included, so agent tests run offline in any language with no model key. Requests are matched by `X-Jackline-Run` and position; a differing request gets 409 `jackline_divergence` with the first difference as a JSON path. `jackline-gateway export --run` writes a run as JSONL fixtures, and `replay --fixtures` serves them.
- **Gateway: tool and data-flow policy.** Named policies check every tool call before the client sees it: `allow_tools`, argument constraints (`at_most`, `at_least`, `one_of`, `pattern`, `max_length`, `required`), `requires_trusted` against untrusted context, and `no_flow` rules on labels. Labels come from the tool results in the request (each tool's `output_label`), from `X-Jackline-Labels`, and stop counting once endorsed with `POST /jackline/v1/endorse`. Tool calls are held back only until complete, in streams and JSON for the Responses, Chat Completions and Messages APIs; enforce mode replaces a blocked call with a text refusal, and shadow mode journals `would_block_tool` or `would_block_flow`.

### Changed

- **Jackline is on PyPI:** `pip install --pre jackline`. The docs now install from PyPI; the GitHub Pages index remains for GitHub-only installs.

## [0.1.0-alpha.2] - 2026-12-03

The second alpha adds the TypeScript package and publishing to npm, PyPI and crates.io. The known limitations of 0.1.0-alpha.1 still apply.

### Added

- **TypeScript package (`jackline` on npm).** The Python host runtime ported to TypeScript on the same kernel, through a native addon built with napi-rs (`crates/jackline-node`): runs, handles, tools, capabilities, budgets and sub-runs, labels and policy, approvals, crash-safe resume, `run.agent`, the mock model, and the Anthropic and MCP adapters. ESM, Node.js 20 or newer, strict types. It writes the same journal format, so the `jackline` CLI and the container image inspect TypeScript journals. Call identities are fixed when a call is made, so `run.gather` replays deterministically in any completion order. Deliberate differences from Python are listed in the docs' TypeScript API page.
- **npm releases.** Version tags build the addon for the wheels' five platforms, pack `jackline` plus one package per platform, smoke-test them, attach them to the GitHub Release, and publish them to npmjs.org with trusted publishing and provenance once the owner has set it up (see RELEASING.md). The npm version comes from the root `Cargo.toml`.
- **PyPI and crates.io releases.** Version tags can also publish the Python package to PyPI and the kernel crates (`jackline-budget`, `jackline-policy`, `jackline-core`, `jackline-journal`) to crates.io, both with trusted publishing, once the owner has set them up (see RELEASING.md). The crates now carry descriptions, READMEs and keywords; `jackline-py` is no longer publishable.
- **CI:** a TypeScript job (build, lint, typecheck, tests and examples on Linux and macOS with Node.js 20 and 22), and ESLint and Prettier for `typescript/` in pre-commit.

### Fixed

- **A flaky approval-expiry test** compared a re-asked request's 50 ms expiry with the time after the resume, which raced on slow CI runners.

## [0.1.0-alpha.1] - 2026-12-03

The first public alpha. The Python library works end to end; the API and the journal format may still change before 1.0. Not for production use.

### Known limitations

- **Replay compares only `code_version`,** not the policy or the Jackline version (G9).
- **The journal's hash chain** catches edits to recorded values, but not extra JSON keys added to an entry or truncation of a run's last entries. It is tamper-evident, not signed.
- **Synchronous (`def`) tools** aren't cut off by a run's deadline.
- **Strict labels refuse legitimate work.** On AgentDojo with Claude Haiku 5.5, 35% of tasks complete under Jackline, against 90% without it.
- **Windows wheels are built but untested,** and the MCP adapter has only been tested against a fake session.

### Added

- **Journal and offline replay (M1).** Every effect is journaled in a hash-chained SQLite journal before it runs. Recorded runs replay with no network, and `Divergence` names the exact call that changed.
- **Hard budgets (M2).** Each call's worst-case cost is reserved before it runs, across money, tokens, steps and a deadline. Sub-agents get carved budgets. Prices are computed in Rust from a versioned price table.
- **Capabilities, labels and data-flow policy (M3).** Capabilities can only be narrowed. Values carry labels for integrity, readers, tags and sources. The `requires_trusted`, `no_flow` and `approve_if_untrusted` rules are checked on every call, along with checked endorsements and MCP manifest pinning.
- **Approvals and crash-safe resume (M4).** Approvals are bound to the exact call. Runs can pause for a human and resume in another process. Irreversible calls interrupted by a crash become `in_doubt` and are never re-run automatically.
- **Agent loops and CLI (M5).** `run.agent(...)` runs tool-using loops. The CLI covers `runs`, `show`, `explain`, `replay`, `verify` and `check`. There's also `llms.txt` and an AGENTS.md template for coding agents.
- **Anthropic adapter,** with server-side refusal fallbacks and structured output.
- **AgentDojo benchmark harness.** It includes a free scripted evaluation and a runner for real models with a hard spending cap.
- **Project infrastructure:**
  - A documentation site.
  - Contributing guide, Code of Conduct and security policy.
  - Pull request and issue templates.
  - Formatters and linters: rustfmt, clippy, ruff, taplo, Prettier and actionlint, run by pre-commit and CI.
  - CI on pull requests, a docs and package-index deploy on every push to `main`, and versioned releases from tags (GitHub Releases, a pip index on GitHub Pages, and a container on ghcr.io).

### Fixed

- **`jl.resume(..., allow_code_change=True)` could repeat an irreversible call (G8, G9).** A changed call was run live in place of a recorded irreversible call that had already gone through, or that was in doubt, without asking its `reconcile`. Now a completed irreversible call stops the resume with `Divergence`, and an in-doubt one is reconciled first: the changed call runs only if the recorded one didn't happen.
- **A `reveal` inside a sub-run didn't taint the parent (G4).** The parent could branch on what its child revealed and still call tools reserved for a trusted context. A reveal now raises the context label of the sub-run and every ancestor.
- **Approval expiry wasn't enforced on resume (G5).** A decision passed to `jl.resume(approvals=...)` after `approval_ttl` was still applied. It is now refused with `ApprovalExpired`. An expired request with no decision is asked again.
- **A tool's own `TimeoutError` was reported as `DeadlineExceeded`,** even with no deadline. It is now an `EffectFailed`. A call cut off at the deadline now tells a model the "out of time" message instead of the generic refusal text.
- **Effect IDs restarted at 0 after a resume,** so `jackline show` repeated IDs and `jackline explain` could show another call's result.
- **Out-of-date messages:** `ApprovalRequired`, `RunExists` and the grant refusal no longer mention unbuilt milestones, `Divergence` messages without a call position read `replay diverged: ...`, and `Run.mode` includes `"resume"`.
- **CLI:** a `--journal` path that doesn't exist is an error (exit code 2) instead of a silently created empty journal, and a bad `module:function` gives a one-line error instead of a traceback.
