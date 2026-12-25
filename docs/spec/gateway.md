# Jackline gateway (M6, draft)

**Status:** Draft 0.2. A first slice is built as a preview; see [Implementation status](#14-implementation-status) and the [gateway guide](../guides/gateway.md).
**Date:** 2026-12-03
**Builds on:** [`guarantees.md`](guarantees.md) (what the kernel promises) and [`kernel-architecture.md`](kernel-architecture.md) (how the kernel is built)

Today Jackline is a library: an agent written in Python or TypeScript wraps its model and tool calls in Jackline handles. This document specifies the next milestone, a **gateway**: the same Rust kernel and journal format, run as an HTTP server that any agent can use by changing one base URL, in any language and any framework.

The work items are named W1 to W8 so they aren't confused with the guarantees G1 to G9.

## 1. Why a gateway

Each part of Jackline exists elsewhere on its own (see [Competitors](../competitors.md)):

- **Budgets and spend logs:** LLM gateways such as LiteLLM, Portkey and Cloudflare AI Gateway enforce spend limits per key or team.
- **Data-flow control:** Microsoft's FIDES ([arXiv 2505.23643](https://arxiv.org/abs/2505.23643)) brings information-flow control to agents as middleware in Microsoft Agent Framework. CaMeL ([arXiv 2503.18813](https://arxiv.org/abs/2503.18813)) shows capabilities on values with privileged and quarantined models, as research code.
- **Record and replay:** many small open-source tools record model calls and serve them back.

No single enforcement point combines them for any language: hard budget reservation, tool capability checks, data-flow labels and deterministic replay (streaming included), all in one journal. FIDES protects agents written in its framework; a budget gateway can't tell a poisoned tool result from a trusted one. That combination, in front of any framework, is the gateway's job.

## 2. What a gateway can and can't enforce

The gateway sees model traffic, not tool execution. Tools run in the agent's own process; the gateway sees tool definitions in a request, tool calls in a response, and tool results when the client sends them back in the next request. That sets its limits:

| Guarantee | Library | Gateway |
|---|---|---|
| G2 Hard, hierarchical budgets | Yes | **Yes**, for model calls |
| G3 Least-privilege tools | Yes | **Yes**: an ungranted call or a call with bad arguments is never released to the client |
| G4 Data-flow policy | Per value | **Coarse**: per context, from the labels of the tool results in it |
| G5 Approvals bound to the exact action | Yes | **Yes for tool calls**: the gateway holds a tool call while a webhook or admin decides its exact digest (single use, fail closed, signed webhook responses); pending requests persist in the journal and a retry after a restart can consume an approved decision, though a live HTTP response isn't resumed |
| G6 Write-ahead, tamper-evident journal | Every effect | Model calls, and tool calls and results as the gateway sees them |
| G7 Faithful replay | Model and tool calls | **Model calls** (W7) |
| G8 Safe resume | Yes | **No**: the gateway can't journal a tool's side effect before it happens, or mark an interrupted irreversible call `in_doubt` |

So the gateway is for budgets, coarse policy and replay of model calls, in any language. Side effects that must not repeat (payments, sends, writes) still need the library around the tool. The docs should say so plainly.

## 3. Goals and non-goals

**Goals**

1. Any agent can use Jackline by changing one base URL.
2. Enforcement is real: an over-budget or forbidden call never reaches the provider, and a forbidden tool call never reaches the client.
3. Shadow mode, so a team can run it on live traffic before trusting it.
4. Journals are safe to keep under GDPR.
5. A production pilot with a design partner, with published numbers.

**Non-goals for M6:** PHP or Go bindings, a Temporal backend, a hosted service, a UI beyond the CLI, new policy primitives beyond what W4 needs.

## 4. W1: the gateway process

`jackline serve --config jackline.toml` runs the Rust kernel as an HTTP server.

**Endpoints.** They match the providers' APIs, so official SDKs need no changes:

| Path | Upstream |
|---|---|
| `POST /v1/responses` | OpenAI Responses API |
| `POST /v1/chat/completions` | OpenAI Chat Completions |
| `POST /v1/messages` | Anthropic Messages |
| `POST /v1/embeddings` | OpenAI embeddings (budget only, no policy) |
| Gemini `:generateContent` / `:streamGenerateContent` / Interactions `/v1beta/interactions` | Google Gemini |
| `/model/{modelId}/converse` and `/converse-stream` | Amazon Bedrock Converse |
| `GET /healthz`, `GET /metrics` | Health and Prometheus |

The upstream base URL and API key come from the config. The client's `Authorization` header authenticates the client to the gateway with a gateway key; the provider key never leaves the gateway.

**Request headers** (all optional):

| Header | Meaning | Default |
|---|---|---|
| `X-Jackline-Scope` | Budget path, most general first, for example `platform/org:12/team:34/conv:abc` | `default` |
| `X-Jackline-Run` | Run ID; requests with the same ID form one run in the journal | A new ID per request |
| `X-Jackline-Mode` | `enforce` or `shadow`; may only narrow the configured mode | From the config |
| `X-Jackline-Policy` | A named policy from the config | The scope's policy |

**Streaming.** Server-sent events pass through as they arrive, and text deltas are never buffered. Tool-call items are buffered until complete, so they can be checked before the client sees them (W4).

**Overhead target.** At p95, under 5 ms added before the first byte, with the journal on local disk.

**Journal failures.** `on_journal_error = "closed" | "open"` per scope. Closed refuses the call; open forwards it and counts an error metric. The default is closed.

**Acceptance**

- The official OpenAI and Anthropic SDKs run their streaming and tool-calling examples through the gateway unchanged.
- A real agent pointed at the gateway passes its own evaluation suite at the same rate as when it calls the provider directly.

## 5. W2: hard budgets with nested scopes

```toml
[[budget]]
scope = "platform"
usd_per_day = 50

[[budget]]
scope = "platform/org:*/team:*"
usd_per_day = 2
calls_per_minute = 60

[[budget]]
scope = "platform/org:*/team:*/conv:*"
usd = 0.25
steps = 12
```

A request is charged to every scope on its path. Wildcards set the limit for each concrete scope they match.

**Reservation before the call.** The worst case is the input tokens times the input price, plus `max_output_tokens` times the output price. Input tokens are counted locally with the model's tokenizer, or bounded by the byte count when the tokenizer is unknown.

- The reservation is made atomically on every scope on the path.
- If any scope would go over its limit, nothing is reserved and the call is refused.
- When the client sends no output cap, the gateway adds one from the config (`default_max_output_tokens`). Without a cap the worst case is unbounded, and the budget couldn't be hard.

**Settlement.** When the final usage event arrives (`response.completed`, or the `message_delta` usage), the real cost replaces the reservation. If the stream breaks without usage, the reservation is kept as the charge and marked `estimated` in the journal.

**Prices.** The kernel's versioned price table, extended to any provider, with separate prices for input, cached input and output, and model aliases. The config can override any price. In enforce mode an unknown model is refused (`unknown_price`), never priced at zero.

**Refusals** use the provider's own error format, so SDKs raise their usual exception: HTTP 429 for a rate limit or 402 for a budget, with `type: "jackline_budget_exceeded"`, the scope and the limit that was hit.

**Storage.** Budget counters live in Redis or Postgres, configurable, as well as SQLite, because a deployment may run more than one gateway node. Atomic reservation across nested scopes on a shared store is the hardest part of W2.

**Acceptance**

- A property test: N concurrent requests against a scope never settle above its limit, across several gateway nodes.
- A stream cut midway is charged the reservation, not zero.

## 6. W3: shadow mode

In `shadow`, every check runs and is journaled with its verdict (`would_refuse_budget`, `would_block_tool`, `would_block_flow`), and the request is forwarded unchanged.

`jackline report --since 7d --scope platform/org:12` prints:

- would-refuse counts by reason;
- cost per scope, next to the provider's reported usage;
- added latency at p50 and p95.

**Acceptance:** a team can run shadow mode on production for a week and answer "what would enforcing have broken?" from the report alone.

## 7. W4: tool capabilities and data flow at the gateway

```toml
[policy.support]
allow_tools = ["search_orders", "get_order", "search_documents"]
deny_unlisted = true

[policy.support.tool.search_documents]
output_label = "untrusted"            # text written by third parties

[policy.support.tool.refund_order]
requires_trusted = true               # refused while untrusted data is in context, unless endorsed
args.amount = { at_most = 100 }
```

**Checks**

1. A call to a tool that wasn't granted is blocked.
2. A call whose arguments break a constraint is blocked.
3. Each tool result in the context gets its tool's `output_label`. The client may also label a message through `X-Jackline-Label` metadata.
4. The context label is the join of every label present.
5. A tool marked `requires_trusted` is blocked while the context carries `untrusted`, unless the client endorsed that data (`POST /jackline/v1/endorse` with the call IDs); a tool that sets `allow_untrusted_typed = true` also accepts `untrusted_typed` extraction fields while still refusing `untrusted`.
6. `no_flow = [["secret:*", "send_email"]]` blocks a call while a matching label is in the context.

**Blocking a streamed call.** The buffered tool call isn't released. In its place the gateway sends a refusal: a text item, or a synthetic tool result the client can see (configurable). The rule that fired is journaled.

**Honest scope.** This is coarse context tainting, as in FIDES. It is safe, but it costs utility: on AgentDojo with Claude Haiku 5.5, strict labels completed 35% of tasks against 90% without a defence. W6 is how utility is won back.

**Acceptance**

- AgentDojo's action-based attacks, run through the gateway with a scripted hijacked model: none get through, as with the library today.
- A real-model run (one OpenAI model, one Anthropic model) is published with utility and attack success, next to the published CaMeL and FIDES numbers.

## 8. W5: a journal you can keep under GDPR

The hash chain and the right to erasure pull against each other. The design resolves it:

- Chain entries hold the hash of each payload, the verdicts, costs and metadata.
- Payloads (prompts and outputs) are stored separately, keyed by their hash.
- Deleting a payload leaves the chain verifiable. `jackline verify` reports "payload erased", not "tampered".

This changes the journal format, which is allowed before 1.0. The same change fixes the two known gaps in the chain: extra JSON keys added to an entry, and truncation of a run's last entries, both of which go undetected today. The format should change once, not twice.

**Payload modes per scope**

- `full`: the payload is stored, after redaction.
- `hashed`: only the hash is stored.
- `none`: metadata only.

**Other controls**

- **Redaction before persistence:** regex rules plus pluggable redactors (emails, phone numbers, IBANs, card numbers). Redaction happens before the payload reaches disk, never after.
- **Retention:** `payload_ttl_days` and `entry_ttl_days` per scope, and a pruning job.
- **Erasure:** `jackline erase --scope platform/org:12` or `--run t-77` deletes payloads and records the erasure in the chain.
- **Storage backends:** SQLite (single node, the default) and Postgres (several nodes).

**Acceptance**

- A run with an email address in the prompt stores no email address in `full` mode.
- After an erasure, `verify` passes and lists the erased payloads.

## 9. W6: quarantined extraction

The CaMeL idea that fits a gateway is a quarantined model.

1. Untrusted text isn't put into the privileged context as free text.
2. It goes through `POST /jackline/v1/extract` with a JSON schema.
3. A model with no tools returns typed fields.
4. Fields of constrained types get a weaker label, `untrusted_typed`: enums, numbers in a range, IDs matching a pattern, and booleans.
5. A policy may allow `untrusted_typed` where it forbids `untrusted`. Free-text fields stay `untrusted`.

**Status:** implemented in the gateway (`POST /jackline/v1/extract`, `[extract]`, `requires_trusted ... allow_untrusted_typed = true`) and in the Python and TypeScript libraries (`run.extract`, `requires_trusted(..., allow_untrusted_typed=True)`). The utility target below hasn't been measured yet.

For example, an agent reads a product page, which is untrusted. Extraction returns `{price: 12.90, in_stock: true, sku: "AB-123"}`. `add_to_cart(sku)` is then allowed, because the SKU is typed and validated. A paragraph of the description isn't.

**Acceptance (target):** on AgentDojo with a real model, the defence costs under 10 points of utility against no defence, with no successful action-based attacks. This is ambitious: today the gap is 55 points, and CaMeL itself loses about 10. Until it's met, the gateway is presented on budgets and replay, not on policy.

## 10. W7: replay as a service

`jackline serve --replay --journal runs.db` serves recorded responses, streaming included, as the recorded server-sent events. A request is matched by run ID, then by its position in the run, and compared with the recording.

On a mismatch the gateway answers 409 with the first differing message (role, index, and a diff of the text): the `Divergence` error over HTTP.

`jackline export --run t-77 > fixture.jsonl` and `jackline serve --replay --fixtures dir/` let a CI job in any language run agent tests offline, with no model key.

**Acceptance:** a real agent's replay test suite runs against the replay server with no model key and gives the same verdicts as against recorded fixtures today.

## 11. W8: operations

- The container image (already published) with `serve` as its entrypoint, configured by file and environment.
- Prometheus metrics: requests; refusals by reason; reserved and settled cost per scope (the scope depth to export is configurable, to bound label cardinality); an added-latency histogram; journal errors.
- Structured logs with no payloads.
- Reloading the config (budgets and policies) without dropping open streams.
- Each release publishes the price table version it ships with.

## 12. Order of work

| Step | Ships | Estimate |
|---|---|---|
| W1 gateway: Responses API, Messages, streaming | Pass-through with a journal | 1.5 weeks |
| W2 budgets with reservation | Hard caps across nodes | 2 to 3 weeks |
| W3 shadow mode and report | Safe to try on production | 0.5 weeks |
| W5 journal privacy | Usable in the EU | 1 week |
| W7 replay server | CI value for anyone | 0.5 weeks |
| W8 operations basics | Runnable in production | 0.5 weeks |
| **Ready for a pilot** | | **about 6 to 7 weeks** |
| W4 tool and flow policy | The policy tier | 1.5 weeks |
| W6 quarantined extraction and benchmark | The utility number | 2 weeks or more |

Estimates are for one experienced engineer. W4 and W6 come after the pilot when the pilot agent's tools are read-only, because the policy checks only start paying once an agent can act.

## 13. Pilot plan

A pilot needs only configuration on the agent's side: the provider base URL pointed at the gateway, and the `X-Jackline-Scope` and `X-Jackline-Run` headers set per conversation and turn. First check that the agent's HTTP client forwards custom headers and streams through a proxy unchanged.

1. **Staging, shadow mode.** The agent's evaluation suite passes at the same rate through the gateway.
2. **One production tenant, shadow mode.** The gateway's cost matches the provider's reported usage within 1% per day; added latency at p95 is under 5 ms; there are no false would-refuse verdicts.
3. **One tenant, budgets enforced.** The agent's own budget code is retired for that tenant.
4. **All tenants enforced,** and the agent's replay tests moved to W7.
5. **Write tools behind W4,** with `requires_trusted` on each one, when the agent gets them.

**Stop rules**

- If the gateway isn't in shadow mode on a production tenant within 3 weeks of starting W1, stop and reassess.
- If added latency or cost disagreement can't be brought within the targets, the gateway waits and Jackline stays a library.

**What to publish afterwards:** conversations served, cost accuracy, overspend prevented, latency added, incidents caught, and the replay suite's runtime and cost.

## 14. Implementation status

The preview (`crates/jackline-gateway`) covers:

- **W1:** `/v1/responses`, `/v1/chat/completions` and `/v1/embeddings` to OpenAI and `/v1/messages` to Anthropic, with streaming as it arrives; other `/v1` paths forwarded unmetered; gateway keys (as a bearer token or `x-api-key`); `/healthz` and `/metrics`.
- **W2:** `usd`, `usd_per_day`, `steps` and `calls_per_minute` on nested scopes, reserved all or nothing before forwarding and settled from usage. Counters are in memory and rebuilt from the journal at startup (one gateway), in Redis shared by several gateways with each reservation one atomic Lua script, or in PostgreSQL shared by several gateways with each reservation one transaction serialized by a per-prefix advisory lock. The input bound counts bytes, then tokens with the model's tokenizer (OpenAI models) when bytes alone would break a money limit; for a Responses API `previous_response_id` continuation it also includes the stored conversation's input and output bound recovered from the journal.
- **W3:** shadow and enforce modes, `jackline-gateway report`.
- **W5:** payload modes per scope (`full`, `hashed`, `none`), redaction before persistence (emails, phone numbers, IBANs, card numbers, custom patterns), retention (`payload_ttl_days`, `entry_ttl_days`), and `erase`. Payloads are stored apart from the hash chain, and erasures are recorded in their own hash-chained log, so `verify` tells erasure from tampering. The journal uses the kernel's run journal format (gateway calls are `gateway_call` intents/results inside the shared `entries`/`heads` schema, with payloads, erasures, labels, approvals and controls in additional tables in the same SQLite file). Each run's head is recorded, and signed with `JACKLINE_JOURNAL_KEY` when set, so removing a run's last calls is detected.

- **W4:** named policies (`allow_tools`, argument constraints, `output_label`, `requires_trusted`, `no_flow`, shell classes, `flat_history`, `strict_history`) chosen by header, scope or default; context labels from the tool results in the request, minus endorsed ones (`POST /jackline/v1/endorse`); tool calls held back until complete in Responses, Chat Completions, Messages, Gemini, Gemini Interactions and Bedrock Converse streams and JSON, replaced by a text refusal in enforce mode and journaled as would-block in shadow. A tool with `requires_trusted = true` and `otherwise = "approve"` holds the call while an `[approvals]` webhook or admin API/CLI decides its exact digest; requests persist in the journal's `approvals` table, approvals are single-use and consumed atomically, deny/timeout/disconnect/mismatched digest or signature refuses the call, and the decision is journaled in `tool_detail.approval`.
- **Post-quantum egress:** every provider connection offers X25519MLKEM768 first, and the journal records each forwarded call's host, TLS version and negotiated key exchange group. `[egress] pq = "observe" | "warn" | "enforce"`; `enforce` refuses a connection that isn't post-quantum before the request is sent (would-refuse in shadow mode). `report` gives the post-quantum share by host, and `jackline-gateway evidence export` writes a window of it as evidence for an auditor, with each call's row hash, its runs' heads and their verification.
- **Meter:** with `[meter] headers = true`, forwarded responses carry the money, steps and time the tightest limits on the scope path have left (`X-Jackline-Budget-Remaining-Usd`, `-Steps`, `-Seconds`, `X-Jackline-Budget-Scope`), for harnesses that show the model a cost meter; `GET /jackline/v1/budget` returns the same as JSON.
- **Time:** `seconds` on a budget rule bounds a run's wall-clock time from its first call, shared across gateways through Redis.
- **Refusals as messages:** with `[refusals] budget = "message"`, a budget refusal in enforce mode is a normal provider-format response (JSON or streamed) whose text names the limit, instead of an HTTP 402; the verdict and journal are unchanged.
- **Sticky labels:** a run's context labels are remembered with their sources and checked on every later request, so editing the history doesn't drop them; `strict_history` makes results for calls the gateway never sent untrusted. Responses API `previous_response_id` chains recorded by this gateway are resolved from the journal for output tool-call attribution, labels and the stored input bound; an unresolved chain is reported and counts as untrusted under `strict_history`. `flat_history` makes user text after an assistant turn untrusted, for clients that send tool results as text. Shared across gateways through a Redis budget store, with endorsements and sent calls.
- **Shell tools:** a tool rule with `shell = { command, allow }` has each shell command classified (`read_only`, `write`, `network`, `execute`, `destructive`, `unknown`) and blocked unless every part's class is allowed. A reading of the command, not a sandbox.
- **Tripwires and kill switch:** `[tripwires]` suspends a key in enforce mode after an unapproved model call or when its settled burn rate crosses a threshold in a rolling window (would-refuse in shadow), and refuses its later calls. `[admin] key_env` enables `/jackline/v1/admin/*` to freeze the whole gateway or suspend/resume one key, authenticated with the admin key and persisted in the journal across restarts; `jackline-gateway kill` drives it from the CLI. Refusals are journaled with `key_id`, and the egress proxy refuses connections while the gateway is frozen or the key suspended.
- **Upstream brake hooks:** `[brakes.openai]` / `[brakes.anthropic]` optionally set an OpenAI org/project hard spend limit or deactivate Anthropic Admin API keys when the gateway freezes, plus per-gateway-key mappings tripped when that key is suspended (automatically by tripwires or through the admin API). Previous settings are read and saved in the journal so unfreeze/resume restores them, multiple holds are tracked per target, local enforcement never waits for upstream calls, and failures are reported in the admin status/results.
- **Egress proxy:** `[proxy] listen` starts a CONNECT and plain-HTTP forward proxy for sandboxed agents. Policies list `allow_hosts` (deny by default); private and special addresses are refused after resolution unless `allow_private`; each connection is journaled in the hash chain (endpoint `connect`), with per-scope connection rates and per-connection byte caps.
- **Gemini:** `generateContent` and `streamGenerateContent` to a `[gemini]` upstream: priced from `usageMetadata`, capped by `generationConfig.maxOutputTokens`, `functionCall` parts through the tool gate, labels from `functionResponse` parts, refusals in Google's error shape. Interactions `/v1beta/interactions` (JSON and SSE) is routed to the same upstream: model from the body, usage from `total_*` counts (thoughts as output), capped by `generation_config.max_output_tokens`, `function_call` steps through the tool gate with `model_output` refusals, labels from `function_call`/`function_result` by `call_id`, and the error-list/message refusal shapes.
- **Amazon Bedrock Converse:** `/model/{modelId}/converse` and `/converse-stream` to a `[bedrock]` upstream, with gateway keys as bearer tokens or AWS access-key ids, gateway-side SigV4 signing, usage metering, `inferenceConfig.maxTokens` caps and `toolUse` checks in JSON and AWS event-stream framing. `InvokeModel`/`InvokeModelWithResponseStream` are not routed yet.
- **Observability:** `[otel]` exports one OTLP/HTTP JSON span and structured log records per call (same trace per run, tool-call events with rule/blocked/approval fields, latency/cost/verdict attributes) to `/v1/traces` and `/v1/logs`. `jackline-gateway report --run RUN` is a per-run log reader with a timeline of model calls, tool calls, approvals, latency and an attention list for dangers; `--json` returns the same data. Per-tool latency is the observed release-to-next-request roundtrip because tools run in the agent process.
- **W6:** `POST /jackline/v1/extract` with an `[extract]` tool-less model, schema-validated fields, `untrusted_typed` labels for constrained fields, sticky run labels, budget settlement, journal metadata and policy opt-in; the libraries have the matching `run.extract` effect.
- **W7:** `jackline-gateway replay` serves runs recorded in `full` mode, from the journal or from `export`ed JSONL fixtures, matched by run and position; a differing request gets 409 with the first difference as a JSON path.

Measured against a fake provider (see [Latency](../guides/gateway.md#latency)): at 200 calls a second, the gateway's own time before forwarding is under 0.1 ms at p95 with budgets in memory and about 1.6 ms with Redis; end to end it adds 2–3 ms at p95 in memory and 3–5 ms with Redis.

### Findings from a design partner's stack (laravel/ai 1.4.1)

These came from running a PHP agent's real HTTP client through the gateway, and they shaped the preview:

1. **Streaming and tool calls pass through a proxy unchanged.** The client reads server-sent events as they arrive; the tool loop's two requests both go through the gateway.
2. **Headers per turn need an HTTP middleware.** The client keeps its provider object after first use, so headers set in its config can't change per turn. A global HTTP middleware limited to the gateway's host works.
3. **A 402 surfaces as "insufficient credits" and a 429 as "rate limited".** The gateway's own error body survives on the previous exception, so the agent can tell a Jackline refusal (`type: jackline_*`) from the provider's.
4. **`Retry-After` must not be sent with a refusal.** The client retries a 429 that carries one of up to 10 seconds; a budget refusal would be retried before the agent saw it.
5. **Other clients in the same app may bypass the gateway.** A second OpenAI client library in the same app reads a different base-URL setting, so pointing one client at the gateway doesn't cover the other.

## 15. Open questions

1. Gateway keys: one per environment, or one per tenant so a single tenant can be revoked?
2. Do budgets live only in the gateway config, or can the agent's backend set per-tenant limits through an admin API?
3. Anthropic Messages in W1, or OpenAI first?

## References

- CaMeL: Debenedetti et al., "Defeating Prompt Injections by Design", [arXiv 2503.18813](https://arxiv.org/abs/2503.18813)
- FIDES: "Securing AI Agents with Information-Flow Control", [arXiv 2505.23643](https://arxiv.org/abs/2505.23643); [Agent Framework security](https://learn.microsoft.com/en-us/agent-framework/agents/security)
- [LiteLLM budgets and rate limits](https://docs.litellm.ai/docs/proxy/users)
- [Cloudflare AI Gateway spend limits](https://developers.cloudflare.com/ai-gateway/features/spend-limits)
- [AgentDojo](https://github.com/ethz-spylab/agentdojo) and [Jackline's results](../benchmarks.md)
